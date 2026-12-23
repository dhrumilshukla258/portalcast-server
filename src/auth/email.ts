import { setting } from "@/config/settings";
import nodemailer from "nodemailer";
import { logger } from "@/infra/logger";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";

/** The Rust front door sends the mails (rust/crates/accounts/src/mail.rs), unless RUST_LEAVE names `accounts`. */
export const rustSendsMail = behindFrontDoor && !(process.env.RUST_LEAVE || "").split(",").some((a) => a.trim() === "accounts");

/**
 * What somebody wrote about themselves, in a letter to somebody else: short, on one line, and nothing a mail
 * program makes a link of by its `://` (rust/crates/accounts/src/mail.rs given).
 */
function given(text: string, most: number): string {
  const line = text.replace(/[\p{Cc}\u2028\u2029]/gu, " ").replaceAll("://", " ");
  return [...line].slice(0, most).join("").trim();
}
const MAX_NAME = 60;
const MAX_ADDRESS = 100;

const ESCAPES: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const escaped = (text: string) => text.replace(/[&<>"']/g, (c) => ESCAPES[c]);

/**
 * Sends an email notification to the ADMIN_EMAIL when a new user registers and is pending approval.
 */
export async function sendAdminApprovalRequest(name: string, email: string): Promise<void> {
  if (rustSendsMail) {
    await frontDoorCall("POST", "/mail/send", { kind: "approval", name, email });
    return;
  }
  name = given(name, MAX_NAME);
  email = given(email, MAX_ADDRESS);
  const adminEmail = setting<string>("adminEmail");
  if (!adminEmail) {
    logger.warn("SMTP Warning: ADMIN_EMAIL is not configured. Approval email skipped.");
    return;
  }

  const host = setting<string>("smtpHost");
  const port = setting<number>("smtpPort");
  const user = setting<string>("smtpUser");
  const pass = setting<string>("smtpPass");
  const from = setting<string>("smtpFrom") || `"Portalcast" <${user}>`;

  if (!host || !user || !pass) {
    logger.warn("SMTP Warning: Mail server host/user/pass is not configured. Approval email skipped.");
    return;
  }

  const transporter = nodemailer.createTransport({
    host,
    port,
    secure: port === 465, // true for 465, false for other ports
    auth: {
      user,
      pass,
    },
  });

  const mailOptions = {
    from,
    to: adminEmail,
    subject: `Approval Request: New User - ${name}`,
    text: `A new user has registered and is pending approval:\n\nName: ${name}\nEmail: ${email}\n\nPlease sign in to the Admin Panel and activate their profile.`,
    html: `<div style="font-family: sans-serif; padding: 20px; color: #333; max-width: 500px; border: 1px solid #e2e8f0; border-radius: 12px;">
      <h2 style="color: #4f46e5; margin-top: 0;">Access Request Pending</h2>
      <p>A new user has signed up and is waiting for your authorization:</p>
      <div style="background-color: #f8fafc; padding: 16px; border-radius: 8px; margin: 16px 0;">
        <p style="margin: 0 0 8px 0;"><strong>Name:</strong> ${escaped(name)}</p>
        <p style="margin: 0;"><strong>Email:</strong> ${escaped(email)}</p>
      </div>
      <p style="font-size: 14px; color: #64748b; line-height: 1.5;">
        Please log in to the portal as an administrator, go to <strong>Admin Panel -> Users</strong>, and toggle their status to <strong>Active</strong> to approve their access.
      </p>
    </div>`,
  };

  try {
    await transporter.sendMail(mailOptions);
    logger.info(`Approval request email sent to admin: ${adminEmail}`);
  } catch (error) {
    logger.error({ err: error }, "Failed to send SMTP approval notification");
  }
}

export async function sendUserApprovedEmail(name: string, email: string): Promise<void> {
  if (rustSendsMail) {
    await frontDoorCall("POST", "/mail/send", { kind: "approved", name, email });
    return;
  }
  name = given(name, MAX_NAME);
  const host = setting<string>("smtpHost");
  const port = setting<number>("smtpPort");
  const user = setting<string>("smtpUser");
  const pass = setting<string>("smtpPass");
  const from = setting<string>("smtpFrom") || `"Portalcast" <${user}>`;

  if (!host || !user || !pass) {
    logger.warn("SMTP Warning: Mail server host/user/pass is not configured. User approval email skipped.");
    return;
  }

  // Assuming nodemailer is already imported at the top of your file
  // import nodemailer from "nodemailer";
  const transporter = nodemailer.createTransport({
    host,
    port,
    secure: port === 465, // true for 465, false for other ports
    auth: {
      user,
      pass,
    },
  });

  const mailOptions = {
    from,
    to: email,
    subject: `Portalcast - Your Account is Approved!`,
    text: `Hello ${name},\n\nGreat news! Your account request for Portalcast has been approved by the administrator.\n\nYou can now log in using your email or Google Sign-In to access the platform.\n\nEnjoy streaming!\n- Portalcast Team`,
    html: `<div style="font-family: sans-serif; padding: 20px; color: #333; max-width: 500px; border: 1px solid #e2e8f0; border-radius: 12px;">
      <h2 style="color: #10b981; margin-top: 0;">Account Approved!</h2>
      <p>Hello ${escaped(name)},</p>
      <p>Great news! Your account request for <strong>Portalcast</strong> has been officially approved by the administrator.</p>
      <div style="background-color: #f8fafc; padding: 16px; border-radius: 8px; margin: 16px 0;">
        <p style="margin: 0; color: #334155;">
          You can now log in using your registered email credentials or via Google Sign-In to access the platform.
        </p>
      </div>
      <p style="font-size: 14px; color: #64748b; line-height: 1.5;">
        Get ready to explore the new visual theme and advanced playback engine. Your ultimate streaming experience starts here!
      </p>
      <p style="margin-top: 24px; font-size: 14px; font-weight: bold; color: #333;">
        Enjoy streaming,<br/>Portalcast Team
      </p>
    </div>`,
  };

  try {
    await transporter.sendMail(mailOptions);
    logger.info(`Approval email successfully sent to user: ${email}`);
  } catch (error) {
    logger.error({ err: error }, "Failed to send SMTP user approval email");
  }
}

/** No name: whoever made the account chose it, maybe with somebody else's address. `origin`: the public address from the settings; null: the mail says where to put the rest. */
export async function sendPasswordResetEmail(email: string, origin: string | null, token: string): Promise<void> {
  const host = setting<string>("smtpHost");
  const port = setting<number>("smtpPort");
  const user = setting<string>("smtpUser");
  const pass = setting<string>("smtpPass");
  const from = setting<string>("smtpFrom") || `"Portalcast" <${user}>`;

  if (!host || !user || !pass) {
    console.warn("SMTP Warning: Mail server host/user/pass is not configured. Password reset email skipped.");
    return;
  }

  const transporter = nodemailer.createTransport({
    host,
    port,
    secure: port === 465,
    auth: {
      user,
      pass,
    },
  });

  const place = `/#/reset-password?token=${token}`;
  const link = `${origin}${place}`;
  const how = origin
    ? `Please use the following link to reset your password:\n\n${link}`
    : `Please open Portalcast at the address you always use, and add this to the end of that address:\n\n${place}`;
  const howHtml = origin
    ? `<p>Click the button below to choose a new password. This link is valid for 1 hour:</p>
      <div style="text-align: center; margin: 24px 0;">
        <a href="${link}" style="background-color: #4f46e5; color: #fff; padding: 12px 24px; border-radius: 8px; text-decoration: none; font-weight: bold; display: inline-block;">Reset Password</a>
      </div>`
    : "<p>Open Portalcast at the address you always use, and add the line below to the end of that address. It is valid for 1 hour:</p>";
  const afterHtml = origin
    ? `If you're having trouble clicking the button, copy and paste the URL below into your web browser:<br/>
        <a href="${link}" style="color: #4f46e5;">${link}</a>`
    : place;

  const mailOptions = {
    from,
    to: email,
    subject: "Portalcast - Reset Your Password",
    text: `Hello,\n\nYou requested a password reset for your Portalcast account.\n\n${how}\n\nThis link will expire in 1 hour.\n\nIf you did not request this, you can safely ignore this email.\n\nBest regards,\nPortalcast Team`,
    html: `<div style="font-family: sans-serif; padding: 20px; color: #333; max-width: 500px; border: 1px solid #e2e8f0; border-radius: 12px;">
      <h2 style="color: #4f46e5; margin-top: 0;">Reset Your Password</h2>
      <p>Hello,</p>
      <p>We received a request to reset the password for your account on <strong>Portalcast</strong>.</p>
      ${howHtml}
      <p style="font-size: 12px; color: #64748b; line-height: 1.5;">
        ${afterHtml}
      </p>
      <hr style="border: 0; border-top: 1px solid #e2e8f0; margin: 24px 0;" />
      <p style="font-size: 12px; color: #64748b;">
        If you did not request this password reset, please ignore this email. Your password will remain unchanged.
      </p>
    </div>`,
  };

  try {
    await transporter.sendMail(mailOptions);
    console.log(`Password reset email successfully sent to: ${email}`);
  } catch (error) {
    console.error("Failed to send SMTP password reset email:", error);
  }
}
