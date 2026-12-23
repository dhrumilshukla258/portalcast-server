import { endStreamsOf } from "@/services/viewerStreams";
import { ServerRoute } from "@hapi/hapi";
import { issueRefreshToken, revokeAllForUser } from "@/services/RefreshTokens";
import { accessTokenFor } from "@/auth/accessToken";
import { clientIp } from "@/infra/clientIp";
import { forgetAccountStatus } from "@/auth/accountStatus";
import { Op, Transaction } from "sequelize";
import { logger } from "@/infra/logger";
import { User } from "../../models/User";
import { requireAdmin } from "../../auth/jwt";
import { hashPassword } from "../../auth/password";
import { sendUserApprovedEmail } from "@/auth/email";
import { socketService } from "@/services/SocketService";
import { streamTracker } from "@/services/StreamTracker";
import { requestMetrics } from "@/services/RequestMetrics";
import { SubtitleChoice } from "@/models/SubtitleChoice";
import { deleteAllProgressOf } from "@/content/viewers";
import { deleteAllListsOf } from "@/content/myList";
import crypto from "crypto";

/** A session as the admin page reads it: its name and who watches, never the stream's own address. */
export function publicSession(s: ReturnType<typeof streamTracker.list>[number]) {
  return {
    ...s,
    key: crypto.createHash("sha256").update(s.key).digest("hex").slice(0, 16),
    resource: "unknown",
  };
}

/** The user fields the admin page may have. */
export const USER_FIELDS = ["id", "email", "name", "role", "isActive", "avatarUrl", "preferences", "lastLogin", "createdAt", "updatedAt"] as const;
/** An account as the admin page may have it. */
export const publicUser = (user: User): Record<string, unknown> => Object.fromEntries(USER_FIELDS.map((field) => [field, (user.toJSON() as any)[field]]));

/** The shortest password an admin may give: as long as at sign-up. */
const MIN_PASSWORD = 8;
const SHORT_PASSWORD = `Password must be at least ${MIN_PASSWORD} characters`;

export const userManagementRoutes: ServerRoute[] = [
  {
    method: "GET",
    path: "/api/admin/streams",
    handler: (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }
      return { count: streamTracker.count(), sessions: streamTracker.list().map(publicSession) };
    },
  },
  {
    method: "GET",
    path: "/api/admin/portal-metrics",
    handler: (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }
      return requestMetrics.snapshot();
    },
  },
  {
    method: "GET",
    path: "/api/admin/stats",
    handler: async (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }

      try {
        const dayAgo = new Date(Date.now() - 24 * 3600 * 1000);
        const weekAgo = new Date(Date.now() - 7 * 24 * 3600 * 1000);

        const [
          totalUsers,
          activeUsers,
          pendingUsers,
          adminUsers,
          loggedInLast24h,
          loggedInLast7d,
          recentLogins,
        ] = await Promise.all([
          User.count(),
          User.count({ where: { isActive: true } }),
          User.count({ where: { isActive: false } }),
          User.count({ where: { role: "admin" } }),
          User.count({ where: { lastLogin: { [Op.gte]: dayAgo } } }),
          User.count({ where: { lastLogin: { [Op.gte]: weekAgo } } }),
          User.findAll({
            where: { lastLogin: { [Op.ne]: null } },
            order: [["lastLogin", "DESC"]],
            limit: 10,
            attributes: ["id", "name", "email", "role", "lastLogin"],
          }),
        ]);

        return {
          users: {
            total: totalUsers,
            active: activeUsers,
            pending: pendingUsers,
            admins: adminUsers,
            loggedInLast24h,
            loggedInLast7d,
          },
          recentLogins,
          connectedDevices: socketService.getActiveDeviceCount(),
          activeStreams: streamTracker.count(),
        };
      } catch (error) {
        logger.error({ err: error }, "Error loading admin stats");
        return h.response({ error: "Internal Server Error" }).code(500);
      }
    },
  },
  {
    method: "GET",
    path: "/api/admin/users",
    handler: async (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }

      try {
        const users = await User.findAll({
          attributes: [...USER_FIELDS],
          order: [["createdAt", "DESC"]]
        });
        // Same raw-model-array serialization quirk as GET /api/user/progress
        // (see the comment there) — `preferences` is also a JSON column and
        // can come back double-encoded as a string instead of a nested object.
        return users.map((u) => {
          const plain = u.toJSON() as any;
          if (typeof plain.preferences === "string") {
            try { plain.preferences = JSON.parse(plain.preferences); } catch { /* leave as-is */ }
          }
          return plain;
        });
      } catch (error) {
        logger.error({ err: error }, "Error listing users");
        return h.response({ error: "Internal Server Error" }).code(500);
      }
    },
  },
  {
    method: "POST",
    path: "/api/admin/users",
    handler: async (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }

      try {
        const payload = request.payload as any;
        const { email, name, role, isActive, password } = payload;

        if (!email || !name) {
          return h.response({ error: "Email and Name are required" }).code(400);
        }

        const normalizedEmail = email.toLowerCase().trim();

        const existing = await User.findOne({ where: { email: normalizedEmail } });
        if (existing) {
          return h.response({ error: "User with this email already exists" }).code(400);
        }

        let passwordFields = {};
        if (password && password.trim().length >= MIN_PASSWORD) {
          const { hash, salt } = hashPassword(password);
          passwordFields = { passwordHash: hash, salt };
        } else if (password) {
          return h.response({ error: SHORT_PASSWORD }).code(400);
        }

        const newUser = await User.create({
          email: normalizedEmail,
          name: name.trim(),
          role: role || "user",
          isActive: isActive !== undefined ? !!isActive : true,
          preferences: {
            preferredContentType: "movie",
            favorites: [],
            recentChannels: []
          },
          ...passwordFields
        });

        // Don't return credentials fields in response
        const resUser = publicUser(newUser);
        return resUser;
      } catch (error) {
        logger.error({ err: error }, "Error creating user");
        return h.response({ error: "Internal Server Error" }).code(500);
      }
    },
  },
  {
    method: "PUT",
    path: "/api/admin/users/{id}",
    handler: async (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }

      try {
        const id = request.params.id as string;
        const payload = request.payload as any;
        const { name, role, isActive, password } = payload;

        const user = await User.findByPk(id);
        if (!user) {
          return h.response({ error: "User not found" }).code(404);
        }
        // Nothing is changed for a request that is refused.
        if (password && password.trim().length < MIN_PASSWORD) {
          return h.response({ error: SHORT_PASSWORD }).code(400);
        }

        if (Number(user.id) === Number(userPayload.userId)) {
          if (isActive === false) {
            return h.response({ error: "You cannot disable your own account" }).code(400);
          }
          if (role && role !== "admin") {
            return h.response({ error: "You cannot change your own admin role" }).code(400);
          }
        }

        // Check if the user is being newly approved
        const wasInactive = !user.isActive;
        const isBeingActivated = isActive === true;
        const isNewlyApproved = wasInactive && isBeingActivated;

        if (name !== undefined) user.name = name.trim();
        if (role !== undefined) user.role = role;
        if (isActive !== undefined) user.isActive = !!isActive;
        if (isActive === false || (role !== undefined && role !== "admin" && user.changed("role"))) {
          await revokeAllForUser(user.id, isActive === false ? "account disabled" : "role changed");
        }

        if (password) {
          const { hash, salt } = hashPassword(password);
          user.passwordHash = hash;
          user.salt = salt;
          user.resetToken = null as any;
          user.resetTokenExpires = null as any;
        }

        if (password) {
          // A new password ends the sign-ins made with the old one.
          await User.sequelize!.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction) => {
            await user.save({ transaction });
            await revokeAllForUser(user.id, "password set by admin", transaction);
          });
        } else {
          await user.save();
        }
        // Only now: what is read again is what was saved.
        forgetAccountStatus(user.id);
        if (password || isActive === false) await endStreamsOf(user);

        // Trigger the approval email if the status changed from inactive to active
        if (isNewlyApproved) {
          sendUserApprovedEmail(user.name, user.email).catch(err => {
            logger.error({ err }, "Failed to send user approval email after admin update");
          });
        }

        const resUser = publicUser(user);
        if (password && Number(user.id) === Number(userPayload.userId)) {
          // Their own password: this sign-in ended with the others, so here is a new one.
          await user.reload();
          return { ...resUser, accessToken: accessTokenFor(user), refreshToken: await issueRefreshToken(user.id, "web", clientIp(request)) };
        }
        return resUser;
      } catch (error) {
        logger.error({ err: error }, "Error updating user");
        return h.response({ error: "Internal Server Error" }).code(500);
      }
    },
  },
  {
    method: "DELETE",
    path: "/api/admin/users/{id}",
    handler: async (request, h) => {
      const userPayload = requireAdmin(request);
      if (!userPayload) {
        return h.response({ error: "Forbidden" }).code(403);
      }

      try {
        const id = request.params.id as string;

        const user = await User.findByPk(id);
        if (!user) {
          return h.response({ error: "User not found" }).code(404);
        }

        // Prevent admin from deleting themselves
        if (Number(user.id) === Number(userPayload.userId)) {
          return h.response({ error: "You cannot delete your own account" }).code(400);
        }

        await revokeAllForUser(user.id, "account deleted");
        forgetAccountStatus(user.id);
        // Their progress, My List and subtitle choices (which counted toward what everyone sees first)
        // go with the account, in one transaction; nobody else's rows are touched.
        const forget = await User.sequelize!.transaction(async (transaction) => {
          const done = await deleteAllProgressOf(user.id, transaction);
          await deleteAllListsOf(user.id, transaction);
          await SubtitleChoice.destroy({ where: { userId: user.id }, transaction });
          await user.destroy({ transaction });
          return done;
        });
        forget();
        await endStreamsOf(user);
        return { success: true, message: "User deleted successfully" };
      } catch (error) {
        logger.error({ err: error }, "Error deleting user");
        return h.response({ error: "Internal Server Error" }).code(500);
      }
    },
  },
];
