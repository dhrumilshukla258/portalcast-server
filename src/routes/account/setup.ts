import { ServerRoute } from "@hapi/hapi";
import { User } from "@/models/User";
import { hashPassword } from "@/auth/password";
import { Transaction } from "sequelize";
import { accessTokenFor } from "@/auth/accessToken";
import { forgetAccountStatus } from "@/auth/accountStatus";
import { SystemConfig } from "@/models/SystemConfig";
import { issueRefreshToken, revokeAllForUser } from "@/services/RefreshTokens";
import { endStreamsOf } from "@/services/viewerStreams";
import { clientIp } from "@/infra/clientIp";
import { saveSetting, setting } from "@/config/settings";
import { logger } from "@/infra/logger";

// First start, like Jellyfin's setup wizard: when the server has no admin account and no
// ADMIN_PASSWORD, the web page asks for one instead of the compose file. The first person
// to finish it becomes admin, so finish it right after installing. Once any admin exists
// (or ADMIN_PASSWORD is set) both routes refuse, permanently.

/** The system_config row that remembers it, also when that admin is gone (rust/crates/accounts/src/sign_in_page.rs DONE_KEY). */
const SETUP_DONE = "setupDone";

export async function needsSetup(transaction?: Transaction): Promise<boolean> {
  if (process.env.ADMIN_PASSWORD) return false;
  if (await User.count({ where: { role: "admin" }, transaction })) return false;
  return !(await SystemConfig.findByPk(SETUP_DONE, { transaction }))?.value?.v;
}

/** There is an admin: the set-up is over for good. */
export async function markSetupDone(transaction?: Transaction): Promise<void> {
  await SystemConfig.upsert({ key: SETUP_DONE, value: { v: true } }, { transaction });
}

/**
 * At each start: a server from before the row existed is done once it has any account; a new one is not
 * until it has an admin.
 */
export async function noteSetup(): Promise<void> {
  if (!(await SystemConfig.findByPk(SETUP_DONE))) await SystemConfig.create({ key: SETUP_DONE, value: { v: (await User.count()) > 0 } } as any);
  if (await User.count({ where: { role: "admin" } })) await markSetupDone();
}

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const MIN_PASSWORD = 10;

export const setupRoutes: ServerRoute[] = [
  {
    method: "GET",
    path: "/api/auth/setup/status",
    handler: async () => ({ needsSetup: await needsSetup(), minPasswordLength: MIN_PASSWORD }),
  },
  {
    method: "POST",
    path: "/api/auth/setup",
    options: { payload: { maxBytes: 16 * 1024 } },
    handler: async (request, h) => {
      if (!(await needsSetup())) return h.response({ error: "Setup is already done. Sign in instead." }).code(409);
      const body = (request.payload || {}) as { name?: string; email?: string; password?: string; clientType?: string };
      const email = String(body.email || "").trim().toLowerCase();
      const name = String(body.name || "").trim().slice(0, 80) || "Administrator";
      const password = String(body.password || "");
      if (!EMAIL_RE.test(email)) return h.response({ error: "Enter a valid email address" }).code(400);
      if (password.length < MIN_PASSWORD) return h.response({ error: `Use a password of at least ${MIN_PASSWORD} characters` }).code(400);

      const { hash, salt } = hashPassword(password);
      // Looks for an admin and makes one in one go: two at once give one.
      let isKnown = false;
      const user = await User.sequelize!.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction) => {
        if (!(await needsSetup(transaction))) return null;
        const known = await User.findOne({ where: { email }, transaction });
        const user = known ?? User.build({ email, name, preferences: { preferredContentType: "movie", favorites: [], recentChannels: [] } } as any);
        Object.assign(user, { role: "admin", isActive: true, passwordHash: hash, salt, name: user.name || name, lastLogin: new Date() });
        if (known) Object.assign(user, { resetToken: null, resetTokenExpires: null });
        await user.save({ transaction });
        // Theirs were an ordinary account's sign-ins, not an admin's.
        if (known) {
          isKnown = true;
          await revokeAllForUser(user.id, "first set-up", transaction);
          await user.reload({ transaction });
        }
        await markSetupDone(transaction);
        return user;
      });
      if (!user) return h.response({ error: "Setup is already done. Sign in instead." }).code(409);
      forgetAccountStatus(user.id);
      if (isKnown) await endStreamsOf(user);
      // The admin email also receives account-approval mails; keep it unless one is set.
      if (!setting<string>("adminEmail")) await saveSetting("adminEmail", email);
      logger.info(`[setup] first admin account created (${email}) from ${clientIp(request)}`);

      const accessToken = accessTokenFor(user);
      const refreshToken = await issueRefreshToken(user.id, body.clientType || "web", clientIp(request));
      return {
        accessToken,
        refreshToken,
        user: { id: user.id, email: user.email, name: user.name, role: "admin", avatarUrl: user.avatarUrl },
      };
    },
  },
];
