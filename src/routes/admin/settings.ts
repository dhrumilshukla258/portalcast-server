import { listJobs, runJobNow } from "@/services/jobs";
import { listAllJobs, refreshJobs, runJobNowAny } from "@/services/jobsRust";
import { ServerRoute } from "@hapi/hapi";
import nodemailer from "nodemailer";
import { requireAdmin } from "@/auth/jwt";
import { rustSendsMail } from "@/auth/email";
import { frontDoorCall } from "@/infra/frontDoor";
import { describeSettings, changeSetting, settingDef, setting, SettingError } from "@/config/settings";
import { recordFromRequest } from "@/services/SecurityEvents";
import { logger } from "@/infra/logger";

const emptied = (notice: string | null) => (notice ? ", its secret emptied" : "");
const answer = (notice: string | null) => ({ ...describeSettings(), ...(notice ? { notice } : {}) });

// Admin → Settings: every server setting (config/settings.ts). Under /api/admin/ (admin-gated
// in server.ts) and re-checked here. Secret values never leave the server: GET masks them,
// PUT accepts a new one, DELETE forgets the saved value. A secret goes only to the address it was
// entered for: a new address empties it unless `secret` comes along, and `notice` says so. Every change is written to the
// security log with the setting's name, never its value.
export const settingsRoutes: ServerRoute[] = [
  {
    // Background jobs (services/jobs.ts, and Rust's: jobsRust.ts): schedule, last result, "Run now".
    method: "GET",
    path: "/api/admin/jobs",
    handler: async (request, h) => {
      if (!requireAdmin(request)) return h.response({ error: "Forbidden" }).code(403);
      await refreshJobs();
      return { items: listAllJobs(listJobs()) };
    },
  },
  {
    method: "POST",
    path: "/api/admin/jobs/{name}/run",
    handler: async (request, h) => {
      if (!requireAdmin(request)) return h.response({ error: "Forbidden" }).code(403);
      const name = String(request.params.name);
      await refreshJobs();
      if (!listAllJobs(listJobs()).some((j) => j.name === name)) return h.response({ error: "Unknown job" }).code(404);
      const started = await runJobNowAny(name, runJobNow);
      return { started, items: listAllJobs(listJobs()) };
    },
  },
  {
    method: "GET",
    path: "/api/admin/settings",
    handler: (request, h) => {
      if (!requireAdmin(request)) return h.response({ error: "Forbidden" }).code(403);
      return describeSettings();
    },
  },
  {
    method: "PUT",
    path: "/api/admin/settings/{key}",
    options: { payload: { maxBytes: 64 * 1024 } },
    handler: async (request, h) => {
      const admin = requireAdmin(request);
      if (!admin) return h.response({ error: "Forbidden" }).code(403);
      const key = String(request.params.key);
      if (!settingDef(key)) return h.response({ error: "Unknown setting" }).code(404);
      let notice: string | null;
      try {
        const { value, secret } = (request.payload ?? {}) as { value?: unknown; secret?: unknown };
        notice = await changeSetting(key, { value, secret });
      } catch (e: any) {
        if (e instanceof SettingError) return h.response({ error: e.message }).code(400);
        throw e;
      }
      recordFromRequest(request, "setting_changed", `${key} saved${emptied(notice)}`, (admin as any).userId ?? null);
      logger.info(`[settings] "${key}" changed in the admin page`);
      return answer(notice);
    },
  },
  {
    method: "DELETE",
    path: "/api/admin/settings/{key}",
    handler: async (request, h) => {
      const admin = requireAdmin(request);
      if (!admin) return h.response({ error: "Forbidden" }).code(403);
      const key = String(request.params.key);
      if (!settingDef(key)) return h.response({ error: "Unknown setting" }).code(404);
      const notice = await changeSetting(key, null);
      recordFromRequest(request, "setting_changed", `${key} reset${emptied(notice)}`, (admin as any).userId ?? null);
      logger.info(`[settings] "${key}" reset to the environment/default value`);
      return answer(notice);
    },
  },
  {
    // Sends a short test mail with the current SMTP settings to the address given (or the
    // admin email), and reports the mail server's own error when it fails.
    method: "POST",
    path: "/api/admin/settings/test-email",
    handler: async (request, h) => {
      if (!requireAdmin(request)) return h.response({ error: "Forbidden" }).code(403);
      const to = String((request.payload as any)?.to || setting<string>("adminEmail") || "").trim();
      if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(to)) return h.response({ error: "Give an email address to send the test to" }).code(400);
      if (rustSendsMail) {
        const sent = await frontDoorCall("POST", "/mail/send", { kind: "test", to }, 60_000).catch((e) => ({ ok: false, error: String(e?.message ?? e) }));
        return sent.ok ? { ok: true, to } : h.response({ error: `The mail was not sent: ${sent.error}` }).code(502);
      }
      const host = setting<string>("smtpHost");
      const port = setting<number>("smtpPort");
      const user = setting<string>("smtpUser");
      const pass = setting<string>("smtpPass");
      if (!host || !user || !pass) return h.response({ error: "Fill in SMTP host, user and password first" }).code(400);
      try {
        const transporter = nodemailer.createTransport({ host, port, secure: port === 465, auth: { user, pass } });
        await transporter.sendMail({
          from: setting<string>("smtpFrom") || `"Portalcast" <${user}>`,
          to,
          subject: "PortalCast test email",
          text: "Email from PortalCast works.",
        });
        return { ok: true, to };
      } catch (e: any) {
        return h.response({ error: `The mail server said: ${String(e?.message ?? e).slice(0, 300)}` }).code(502);
      }
    },
  },
];
