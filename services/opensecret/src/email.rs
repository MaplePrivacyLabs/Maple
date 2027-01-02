mod maple_templates;

use crate::models::{org_projects::OrgProject, project_settings::EmailSettings};
use crate::AppMode;
use crate::DBError;
use crate::PROJECT_RESEND_API_KEY;
use chrono::{Duration, Utc};
use std::sync::LazyLock;
use tracing::error;
use uuid::Uuid;

const DEFAULT_RESEND_BASE_URL: &str = "https://api.resend.com";
const RESEND_USER_AGENT: &str = concat!("opensecret/", env!("CARGO_PKG_VERSION"));
static RESEND_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    crate::http_client::client_builder()
        .user_agent(RESEND_USER_AGENT)
        // Never follow redirects on the Resend API so Bearer credentials cannot
        // be forwarded to an unexpected host.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("Resend HTTP client should build")
});

#[derive(serde::Deserialize)]
struct SendEmailResponse {
    id: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct CreateEmailBaseOptions {
    from: String,
    to: Vec<String>,
    subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scheduled_at: Option<String>,
}

impl CreateEmailBaseOptions {
    fn new(
        from: impl Into<String>,
        to: impl IntoIterator<Item = impl Into<String>>,
        subject: impl Into<String>,
    ) -> Self {
        Self {
            from: from.into(),
            to: to.into_iter().map(Into::into).collect(),
            subject: subject.into(),
            html: None,
            reply_to: None,
            scheduled_at: None,
        }
    }

    fn with_html(mut self, html: &str) -> Self {
        self.html = Some(html.to_owned());
        self
    }

    fn with_reply(mut self, address: &str) -> Self {
        self.reply_to
            .get_or_insert_with(Vec::new)
            .push(address.to_owned());
        self
    }

    fn with_scheduled_at(mut self, scheduled_at: &str) -> Self {
        self.scheduled_at = Some(scheduled_at.to_owned());
        self
    }
}

struct Resend {
    emails: ResendEmails,
}

struct ResendEmails {
    api_key: zeroize::Zeroizing<String>,
    base_url: String,
}

impl Resend {
    fn new(api_key: &str) -> Self {
        let base_url = std::env::var("RESEND_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RESEND_BASE_URL.to_string());
        Self::with_base_url(api_key, base_url)
    }

    fn with_base_url(api_key: &str, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        Self {
            emails: ResendEmails {
                api_key: zeroize::Zeroizing::new(api_key.to_owned()),
                base_url: base_url.trim_end_matches('/').to_owned(),
            },
        }
    }
}

impl ResendEmails {
    async fn send(&self, email: CreateEmailBaseOptions) -> Result<String, String> {
        let url = format!("{}/emails", self.base_url);
        let response = RESEND_HTTP_CLIENT
            .post(&url)
            .bearer_auth(self.api_key.as_str())
            .json(&email)
            .send()
            .await
            .map_err(|_| "Resend HTTP request failed".to_string())?;

        if !response.status().is_success() {
            return Err(format!(
                "Resend API returned HTTP {}",
                response.status().as_u16()
            ));
        }

        let ack: SendEmailResponse = response
            .json()
            .await
            .map_err(|_| "Resend API returned malformed acknowledgment".to_string())?;
        if ack.id.trim().is_empty() {
            return Err("Resend API returned empty email id".to_string());
        }

        Ok(ack.id)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EmailError {
    #[error("Unknown Email error")]
    UnknownError,
    #[error("Resend API key not found")]
    ApiKeyNotFound,
    #[error("Project email settings not found")]
    ProjectSettingsNotFound,
    #[error("Project email settings incomplete")]
    IncompleteSettings,
    #[error("Database error: {0}")]
    DatabaseError(#[from] DBError),
}

const DEV_EMAIL_VERIFICATION_URL: &str = "https://app-dev.maple.ai/verify";
/// Pre-cutover Dev database rows still hold this retired hostname until updated.
/// Startup and outbound email reads normalize it to `DEV_EMAIL_VERIFICATION_URL`
/// so rolling Dev deploys work without downtime; `PUT /settings/email` rejects it.
const LEGACY_DEV_EMAIL_VERIFICATION_URL: &str = "https://dev.secretgpt.ai/verify";

/// Normalize only the retired Dev verification URL on read/startup paths.
/// Production, Local, and all other values pass through unchanged.
pub(crate) fn normalize_hosted_email_settings(
    mode: &AppMode,
    mut settings: EmailSettings,
) -> EmailSettings {
    if *mode == AppMode::Dev && settings.email_verification_url == LEGACY_DEV_EMAIL_VERIFICATION_URL
    {
        settings.email_verification_url = DEV_EMAIL_VERIFICATION_URL.to_string();
    }
    settings
}

/// Keep the sender and the full verification base in one environment-specific
/// tuple. A syntactically valid URL is not sufficient for a verification link.
pub(crate) fn validate_email_settings(
    mode: &AppMode,
    settings: &EmailSettings,
) -> Result<(), EmailError> {
    if settings.provider != "resend" || settings.send_from.is_empty() {
        return Err(EmailError::IncompleteSettings);
    }
    let approved = match mode {
        AppMode::Local => return Ok(()),
        AppMode::Prod => ("hello@email.trymaple.ai", "https://trymaple.ai/verify"),
        AppMode::Dev => ("dev@email.trymaple.ai", DEV_EMAIL_VERIFICATION_URL),
        _ => return Err(EmailError::IncompleteSettings),
    };
    if (
        settings.send_from.as_str(),
        settings.email_verification_url.as_str(),
    ) != approved
    {
        return Err(EmailError::IncompleteSettings);
    }
    Ok(())
}

fn email_project(state: &crate::AppState, project_id: i32) -> Result<OrgProject, EmailError> {
    if !state.allows_project(project_id) {
        return Err(EmailError::IncompleteSettings);
    }
    let project = state.db.get_org_project_by_id(project_id)?;
    if state.hosted.is_some_and(|maple| !maple.matches(&project)) {
        return Err(EmailError::IncompleteSettings);
    }
    Ok(project)
}

fn get_project_email_settings(
    app_state: &crate::AppState,
    project_id: i32,
) -> Result<(String, EmailSettings), EmailError> {
    // Get project email settings
    let email_settings = normalize_hosted_email_settings(
        &app_state.app_mode,
        app_state
            .db
            .get_project_email_settings(project_id)?
            .ok_or(EmailError::ProjectSettingsNotFound)?,
    );

    validate_email_settings(&app_state.app_mode, &email_settings)?;

    // Get project's Resend API key
    let secret = app_state
        .db
        .get_org_project_secret_by_key_name_and_project(PROJECT_RESEND_API_KEY, project_id)?
        .filter(|row| crate::hosted::approved_mail_key(&app_state.app_mode, &row.secret_enc))
        .ok_or(EmailError::ApiKeyNotFound)?;

    // Decrypt the API key
    let secret_key = secp256k1::SecretKey::from_slice(&app_state.enclave_key)
        .map_err(|_| EmailError::UnknownError)?;
    let api_key = String::from_utf8(
        crate::encrypt::decrypt_with_key(&secret_key, &secret.secret_enc)
            .map_err(|_| EmailError::UnknownError)?,
    )
    .map_err(|_| EmailError::UnknownError)?;

    Ok((api_key, email_settings))
}

// Preserve the existing delivery contract. Preparation errors are returned
// to the caller. A provider failure is best effort and its body stays private.
async fn send_best_effort(api_key: &str, email: CreateEmailBaseOptions) {
    if Resend::new(api_key).emails.send(email).await.is_err() {
        error!("Failed to send email");
    }
}

// TODO remove the send email and do it outside of the enclave
pub async fn send_hello_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
) -> Result<(), EmailError> {
    // Get project name
    let project = email_project(app_state, project_id)?;

    // Only send welcome email for Maple project for now. It has no team
    // sign-off, so it needs no organization name.
    let Some(message) = account_message(AccountEmail::Welcome, &project.name, "")? else {
        tracing::debug!("Skipping welcome email for non-Maple project");
        return Ok(());
    };

    tracing::debug!("Sending maple hello email");

    let (api_key, email_settings) = get_project_email_settings(app_state, project_id)?;

    let to = [to_email];

    // Schedule the email to be sent 5 minutes from now
    let scheduled_time = Utc::now() + Duration::minutes(5);
    let scheduled_at = scheduled_time.to_rfc3339();

    let email = CreateEmailBaseOptions::new(
        sender(&project.name, &email_settings.send_from),
        to,
        message.subject,
    )
    .with_html(&message.html)
    .with_scheduled_at(&scheduled_at);

    let email = with_account_reply_to(email, &project.name);
    send_best_effort(&api_key, email).await;
    Ok(())
}

/// Pair the project name with its sending address so inboxes show "Maple"
/// rather than the address's local part ("hello"). The project settings only
/// store a bare address, so the display name is added here.
fn sender(project_name: &str, address: &str) -> String {
    // Keep only characters that are safe unquoted in a From display name.
    let name: String = project_name
        .chars()
        .filter(|c| c.is_alphanumeric() || " !#$%&'*+-/=?^_`{|}~".contains(*c))
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        address.to_string()
    } else {
        format!("{name} <{address}>")
    }
}

fn is_maple_project(project_name: &str) -> bool {
    project_name == "Maple"
}

/// Maple's project lives in the OpenSecret org, so the org name is the wrong
/// sign-off for Maple account mail. Other projects keep the organization name.
fn account_team_name(project_name: &str, org_name: &str) -> String {
    if is_maple_project(project_name) {
        project_name.to_string()
    } else {
        org_name.to_string()
    }
}

fn account_support_email(project_name: &str) -> &'static str {
    if is_maple_project(project_name) {
        "support@maple.ai"
    } else {
        "support@opensecret.cloud"
    }
}

/// Point Maple account replies at its support inbox rather than relying on
/// the project-configured sending address to receive mail. Other projects
/// keep their configured sending address for replies.
fn account_reply_to(project_name: &str) -> Option<&'static str> {
    is_maple_project(project_name).then_some(account_support_email(project_name))
}

fn with_account_reply_to(
    email: CreateEmailBaseOptions,
    project_name: &str,
) -> CreateEmailBaseOptions {
    match account_reply_to(project_name) {
        Some(address) => email.with_reply(address),
        None => email,
    }
}

/// Notification metadata only: recovery secrets never enter the email layer.
#[derive(Clone, Copy)]
pub enum RecoveryCodeEvent {
    Enrolled,
    Rotated,
    Disabled,
}

impl RecoveryCodeEvent {
    fn title(self) -> &'static str {
        match self {
            Self::Enrolled => "Recovery code enabled",
            Self::Rotated => "Recovery code replaced",
            Self::Disabled => "Recovery code disabled",
        }
    }

    fn details(self) -> &'static str {
        match self {
            Self::Enrolled => "A recovery code was created for your account. Keep it somewhere safe: it can help you reset your password without losing your encrypted data. We will never include your recovery code in an email.",
            Self::Rotated => "A new recovery code was created for your account. Your previous code no longer works. Keep the new code somewhere safe. We will never include your recovery code in an email.",
            Self::Disabled => "Your recovery code was removed and no longer works. Without a recovery code, resetting your password will delete your encrypted data. You can create a new recovery code to enable recovery again.",
        }
    }
}

/// Notification metadata only: passkey credentials never enter the email layer.
#[derive(Clone, Copy)]
pub enum PasskeyEvent {
    Enrolled,
    Removed,
    Disabled,
}

impl PasskeyEvent {
    fn title(self) -> &'static str {
        match self {
            Self::Enrolled => "Passkey added",
            Self::Removed => "Passkey removed",
            Self::Disabled => "Two-factor authentication disabled",
        }
    }

    fn details(self) -> &'static str {
        match self {
            Self::Enrolled => "A passkey was added to your account for two-factor authentication. If you set up this passkey, no action is needed.",
            Self::Removed => "A passkey was removed from your account. Your remaining passkeys still protect your account with two-factor authentication.",
            Self::Disabled => "Your last passkey was removed, so passkey two-factor authentication is no longer enabled on your account. You can add a new passkey at any time in your account security settings.",
        }
    }
}

#[derive(Clone, Copy)]
pub enum PasswordResetRecovery {
    Removed { passkeys_removed: bool },
    Used { passkeys_removed: bool },
}

impl PasswordResetRecovery {
    fn follow_up(self) -> &'static str {
        match self {
            Self::Used { .. } => "Reset your password using your recovery code and access to your account email, then replace the recovery code. Contact support if you cannot regain access.",
            Self::Removed { .. } => "Change your password again if you suspect any unauthorized access.",
        }
    }

    fn details(self) -> String {
        let details = match self {
            Self::Removed { .. } => "This reset deleted your encrypted data and removed any recovery code on your account. Any previous recovery code no longer works. Create a new recovery code if you want to use recovery again.",
            Self::Used { .. } => "Your recovery code was used to reset your password. Your encrypted data was preserved, and the same recovery code still works.",
        };
        match self {
            Self::Removed { passkeys_removed: true } | Self::Used { passkeys_removed: true } =>
                format!("All passkeys were removed from your account. Passkey two-factor authentication was disabled, and all other sessions were signed out. {details}"),
            _ => details.to_owned(),
        }
    }
}

/// An account email for one of a project's users, with the values it shows.
#[derive(Clone, Copy)]
enum AccountEmail<'a> {
    Welcome,
    Verification { url: &'a str, code: &'a str },
    PasswordReset { code: &'a str },
    PasswordResetConfirmation { recovery: PasswordResetRecovery },
    RecoveryCodeChange { event: RecoveryCodeEvent },
    PasskeyChange { event: PasskeyEvent },
    AccountDeletion { code: &'a str },
    AccountDeletionConfirmation,
}

struct AccountMessage {
    subject: String,
    html: String,
}

/// Build a project's account email, or `None` when the project doesn't send
/// it. Maple gets the redesigned templates. Every other project keeps its
/// legacy layout and gets no welcome email. Only the email that
/// will be sent is rendered. Kept free of I/O so tests cover this switch.
fn account_message(
    email: AccountEmail<'_>,
    project_name: &str,
    org_name: &str,
) -> Result<Option<AccountMessage>, EmailError> {
    let team_name = account_team_name(project_name, org_name);
    let support_email = account_support_email(project_name);

    if is_maple_project(project_name) {
        return maple_templates::render(email, project_name, &team_name, support_email)
            .map(Some)
            .map_err(|e| {
                error!("Failed to render Maple account email: {:?}", e);
                EmailError::UnknownError
            });
    }

    let (subject, html) = match email {
        AccountEmail::Welcome => return Ok(None),
        AccountEmail::Verification { url, code } => (
            format!("Verify Your {} Account", project_name),
            legacy_verification_html(project_name, &team_name, url, code),
        ),
        AccountEmail::PasswordReset { code } => (
            format!("Reset Your {} Password", project_name),
            legacy_password_reset_html(project_name, &team_name, code),
        ),
        AccountEmail::PasswordResetConfirmation { recovery } => (
            format!("Your {} Password Has Been Reset", project_name),
            legacy_password_reset_confirmation_html(
                project_name,
                &team_name,
                support_email,
                recovery,
            ),
        ),
        AccountEmail::RecoveryCodeChange { event } => (
            format!("{} for your {} account", event.title(), project_name),
            legacy_recovery_code_html(project_name, &team_name, support_email, event),
        ),
        AccountEmail::PasskeyChange { event } => (
            format!("{} for your {} account", event.title(), project_name),
            legacy_passkey_change_html(project_name, &team_name, support_email, event),
        ),
        AccountEmail::AccountDeletion { code } => (
            format!("Account Deletion Request for Your {} Account", project_name),
            legacy_account_deletion_html(project_name, &team_name, code),
        ),
        AccountEmail::AccountDeletionConfirmation => (
            format!("Your {} Account Has Been Deleted", project_name),
            legacy_account_deletion_confirmation_html(project_name, &team_name, support_email),
        ),
    };
    Ok(Some(AccountMessage { subject, html }))
}

// The legacy templates below are the original account emails, still sent by
// every project except Maple. Reset confirmations add recovery details; the
// other existing messages keep their original HTML.

fn legacy_verification_html(
    project_name: &str,
    team_name: &str,
    verification_url: &str,
    verification_code: &str,
) -> String {
    format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Verify Your {} Account</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
                .button {{ display: inline-block; padding: 10px 20px; background-color: black; color: #ffffff; text-decoration: none; border-radius: 5px; }}
                .code {{ background-color: rgba(1,1,1,0.05); padding: 10px; border-radius: 5px; font-family: monospace; font-size: 16px; }}
            </style>
        </head>
        <body>
            <div class="container">
                
                <h1>Welcome to {}!</h1>
                <p>Thank you for registering. To complete your account setup, please verify your email address by clicking the button below:</p>
                <p>
                    <a href="{}" class="button">Verify Your Email</a>
                </p>
                <p>If the button doesn't work, you can copy and paste the following link into your browser:</p>
                <p>{}</p>
                <p>Alternatively, you can use the following verification code:</p>
                <p class="code">{}</p>
                <p>This verification link and code will expire in 24 hours.</p>
                <p>If you didn't create an account with {}, please ignore this email.</p>
                <p>Best regards,<br>The {} Team</p>
            </div>
        </body>
        </html>
        "#,
        project_name,
        project_name,
        verification_url,
        verification_url,
        verification_code,
        project_name,
        team_name
    )
}

fn legacy_password_reset_html(
    project_name: &str,
    team_name: &str,
    alphanumeric_code: &str,
) -> String {
    format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Reset Your {} Password</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
                .code {{ background-color: rgba(1,1,1,0.05); padding: 10px; border-radius: 5px; font-family: monospace; font-size: 16px; }}
            </style>
        </head>
        <body>
            <div class="container">
                
                <h1>Reset Your {} Password</h1>
                <p>We received a request to reset your {} account password. If you didn't make this request, you can ignore this email.</p>
                <p>To reset your password, use the following code:</p>
                <p class="code">{}</p>
                <p>This code will expire in 24 hours.</p>
                <p>If you have any issues, please contact our support team.</p>
                <p>Best regards,<br>The {} Team</p>
            </div>
        </body>
        </html>
        "#,
        project_name, project_name, project_name, alphanumeric_code, team_name
    )
}

fn legacy_password_reset_confirmation_html(
    project_name: &str,
    team_name: &str,
    support_email: &str,
    recovery: PasswordResetRecovery,
) -> String {
    format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Password Reset Confirmation</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
            </style>
        </head>
        <body>
            <div class="container">
                
                <h1>Password Reset Confirmation</h1>
                <p>Your {} account password has been successfully reset.</p>
                <p>{}</p>
                <p>If you did not initiate this password reset, please contact us immediately at <a href="mailto:{}">{}</a>.</p>
                <p>For security reasons, we recommend that you:</p>
                <ul>
                    <li>{}</li>
                    <li>Review your account activity for any suspicious actions.</li>
                </ul>
                <p>If you have any questions or concerns, please don't hesitate to reach out to our support team.</p>
                <p>Best regards,<br>The {} Team</p>
            </div>
        </body>
        </html>
        "#,
        project_name,
        recovery.details(),
        support_email,
        support_email,
        recovery.follow_up(),
        team_name
    )
}

fn legacy_recovery_code_html(
    project_name: &str,
    team_name: &str,
    support_email: &str,
    event: RecoveryCodeEvent,
) -> String {
    // Escape project/organization names before placing them in this new template.
    let project = maple_templates::escape_html(project_name);
    let team = maple_templates::escape_html(team_name);
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0"><title>{title}</title></head>
<body style="font-family:ui-sans-serif,system-ui,sans-serif;"><div style="max-width:600px;margin:0 auto;padding:20px;">
<h1>{title}</h1><p>A security setting changed on your {project} account.</p><p>{details}</p>
<p>If you did not make this change, change your password and review your recovery settings, then contact us immediately at <a href="mailto:{support_email}">{support_email}</a>.</p>
<p>Best regards,<br>The {team} Team</p></div></body></html>"#,
        title = event.title(),
        details = maple_templates::escape_html(event.details()),
    )
}

fn legacy_passkey_change_html(
    project_name: &str,
    team_name: &str,
    support_email: &str,
    event: PasskeyEvent,
) -> String {
    let project = maple_templates::escape_html(project_name);
    let team = maple_templates::escape_html(team_name);
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0"><title>{title}</title></head>
<body style="font-family:ui-sans-serif,system-ui,sans-serif;"><div style="max-width:600px;margin:0 auto;padding:20px;">
<h1>{title}</h1><p>A security setting changed on your {project} account.</p><p>{details}</p>
<p>If you did not make this change, change your password and review your passkeys and active sessions, then contact us immediately at <a href="mailto:{support_email}">{support_email}</a>.</p>
<p>Best regards,<br>The {team} Team</p></div></body></html>"#,
        title = event.title(),
        details = maple_templates::escape_html(event.details()),
    )
}

fn legacy_account_deletion_html(
    project_name: &str,
    team_name: &str,
    confirmation_code: &str,
) -> String {
    format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Account Deletion Request</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
                .code {{ background-color: rgba(1,1,1,0.05); padding: 10px; border-radius: 5px; font-family: monospace; font-size: 16px; }}
                .warning {{ color: #e74c3c; }}
            </style>
        </head>
        <body>
            <div class="container">
                
                <h1>Account Deletion Request</h1>
                <p>We received a request to delete your {} account. <span class="warning">This action is permanent and cannot be undone.</span></p>
                <p>To confirm your account deletion, use the following confirmation code:</p>
                <p class="code">{}</p>
                <p>This confirmation code will expire in 24 hours.</p>
                <p>If you did not request this account deletion, please ignore this email, and your account will remain active. If you have any concerns about account security, please contact our support team.</p>
                <p>Best regards,<br>The {} Team</p>
            </div>
        </body>
        </html>
        "#,
        project_name, confirmation_code, team_name
    )
}

fn legacy_account_deletion_confirmation_html(
    project_name: &str,
    team_name: &str,
    support_email: &str,
) -> String {
    format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Account Deletion Confirmation</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
            </style>
        </head>
        <body>
            <div class="container">
                
                <h1>Account Deletion Confirmation</h1>
                <p>Your {} account has been successfully deleted along with all associated data.</p>
                <p>If you did not request this account deletion, please contact us immediately at <a href="mailto:{}">{}</a>.</p>
                <p>Thank you for your time with us. We hope to see you again in the future.</p>
                <p>Best regards,<br>The {} Team</p>
            </div>
        </body>
        </html>
        "#,
        project_name, support_email, support_email, team_name
    )
}

fn verification_message(
    email_settings: &EmailSettings,
    verification_code: Uuid,
    project_name: &str,
    org_name: &str,
) -> Result<Option<AccountMessage>, EmailError> {
    // Ensure base URL has exactly one trailing slash
    let base_url = email_settings.email_verification_url.trim_end_matches('/');
    let verification_url = format!("{}/{}", base_url, verification_code);
    let verification_code = verification_code.to_string();

    account_message(
        AccountEmail::Verification {
            url: &verification_url,
            code: &verification_code,
        },
        project_name,
        org_name,
    )
}

pub(crate) fn prepare_verification_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
    verification_code: uuid::Uuid,
) -> Result<Option<(String, CreateEmailBaseOptions)>, EmailError> {
    let project = email_project(app_state, project_id)?;
    let (api_key, email_settings) = get_project_email_settings(app_state, project_id)?;

    // Get organization name for the team signature
    let org = app_state.db.get_org_by_id(project.org_id).map_err(|e| {
        error!("Failed to get organization: {}", e);
        EmailError::UnknownError
    })?;

    let to = [to_email];

    let Some(message) =
        verification_message(&email_settings, verification_code, &project.name, &org.name)?
    else {
        return Ok(None);
    };

    let email = CreateEmailBaseOptions::new(
        sender(&project.name, &email_settings.send_from),
        to,
        message.subject,
    )
    .with_html(&message.html);

    Ok(Some((api_key, with_account_reply_to(email, &project.name))))
}

pub async fn send_verification_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
    verification_code: uuid::Uuid,
) -> Result<(), EmailError> {
    let Some((api_key, email)) =
        prepare_verification_email(app_state, project_id, to_email, verification_code)?
    else {
        return Ok(());
    };
    send_best_effort(&api_key, email).await;
    Ok(())
}

pub async fn send_password_reset_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
    alphanumeric_code: String,
) -> Result<(), EmailError> {
    let project = email_project(app_state, project_id)?;
    let (api_key, email_settings) = get_project_email_settings(app_state, project_id)?;

    // Get organization name for the team signature
    let org = app_state.db.get_org_by_id(project.org_id).map_err(|e| {
        error!("Failed to get organization: {}", e);
        EmailError::UnknownError
    })?;

    let to = [to_email];

    let Some(message) = account_message(
        AccountEmail::PasswordReset {
            code: &alphanumeric_code,
        },
        &project.name,
        &org.name,
    )?
    else {
        return Ok(());
    };

    let email = CreateEmailBaseOptions::new(
        sender(&project.name, &email_settings.send_from),
        to,
        message.subject,
    )
    .with_html(&message.html);

    let email = with_account_reply_to(email, &project.name);
    send_best_effort(&api_key, email).await;
    Ok(())
}

pub async fn send_password_reset_confirmation_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
    recovery: PasswordResetRecovery,
) -> Result<(), EmailError> {
    send_account_security_email(
        app_state,
        project_id,
        to_email,
        AccountEmail::PasswordResetConfirmation { recovery },
    )
    .await
}

/// Called only after the credential mutation commits. Delivery is best effort,
/// just like reset confirmations; it must not prevent returning a one-time code.
pub fn notify_recovery_code_changed(
    app_state: &crate::AppState,
    user: &crate::models::users::User,
    event: RecoveryCodeEvent,
) {
    let Some(to_email) = user.email.clone() else {
        return;
    };
    let app_state = app_state.clone();
    let project_id = user.project_id;
    tokio::spawn(async move {
        if let Err(e) = send_account_security_email(
            &app_state,
            project_id,
            to_email,
            AccountEmail::RecoveryCodeChange { event },
        )
        .await
        {
            error!("Failed to send recovery code notification: {:?}", e);
        }
    });
}

/// Called only after a passkey enrollment or removal transaction commits.
/// Delivery is best effort and never blocks returning the passkey response.
pub fn notify_passkey_changed(
    app_state: &crate::AppState,
    user: &crate::models::users::User,
    event: PasskeyEvent,
) {
    let Some(to_email) = user.email.clone() else {
        return;
    };
    let app_state = app_state.clone();
    let project_id = user.project_id;
    tokio::spawn(async move {
        if let Err(e) = send_account_security_email(
            &app_state,
            project_id,
            to_email,
            AccountEmail::PasskeyChange { event },
        )
        .await
        {
            error!("Failed to send passkey security notification: {:?}", e);
        }
    });
}

fn account_security_sender(
    app_state: &crate::AppState,
    project_id: i32,
) -> Result<(Resend, String), EmailError> {
    #[cfg(test)]
    if let Some(mock) = &app_state.mock_resend {
        return Ok((
            Resend::with_base_url("test", &mock.url),
            "security@example.com".into(),
        ));
    }
    let (api_key, settings) = get_project_email_settings(app_state, project_id)?;
    Ok((Resend::new(&api_key), settings.send_from))
}

async fn send_account_security_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
    notification: AccountEmail<'_>,
) -> Result<(), EmailError> {
    let project = email_project(app_state, project_id)?;
    let (client, from) = account_security_sender(app_state, project_id)?;

    // Get organization name for the team signature
    let org = app_state.db.get_org_by_id(project.org_id).map_err(|e| {
        error!("Failed to get organization: {}", e);
        EmailError::UnknownError
    })?;

    let Some(message) = account_message(notification, &project.name, &org.name)? else {
        return Ok(());
    };

    let email =
        CreateEmailBaseOptions::new(sender(&project.name, &from), [to_email], message.subject)
            .with_html(&message.html);

    let email = with_account_reply_to(email, &project.name);
    client.emails.send(email).await.map_err(|_| {
        error!("Account security notification delivery failed");
        EmailError::UnknownError
    })?;
    Ok(())
}

pub async fn send_platform_verification_email(
    app_state: &crate::AppState,
    resend_api_key: Option<String>,
    to_email: String,
    verification_code: uuid::Uuid,
) -> Result<(), EmailError> {
    if resend_api_key.is_none() {
        return Err(EmailError::ApiKeyNotFound);
    }
    let api_key = resend_api_key.expect("just checked");

    let to = [to_email];
    let from_email = from_opensecret_email(app_state.app_mode.clone());
    let subject = "Verify Your OpenSecret Account";

    let base_url = match app_state.app_mode {
        AppMode::Local => "http://localhost:5173",
        AppMode::Dev => "https://dev.opensecret.cloud",
        AppMode::Preview => "https://preview.opensecret.cloud",
        AppMode::Prod => "https://app.opensecret.cloud",
        AppMode::Custom(_) => "https://preview.opensecret.cloud",
    };

    let verification_url = format!("{}/verify/{}", base_url, verification_code);

    let html_content = format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Verify Your OpenSecret Account</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
                .button {{ display: inline-block; padding: 10px 20px; background-color: black; color: #ffffff; text-decoration: none; border-radius: 5px; }}
                .code {{ background-color: rgba(1,1,1,0.05); padding: 10px; border-radius: 5px; font-family: monospace; font-size: 16px; }}
            </style>
        </head>
        <body>
            <div class="container">
                <h1>Welcome to OpenSecret!</h1>
                <p>Thank you for registering. To complete your account setup, please verify your email address by clicking the button below:</p>
                <p>
                    <a href="{}" class="button">Verify Your Email</a>
                </p>
                <p>If the button doesn't work, you can copy and paste the following link into your browser:</p>
                <p>{}</p>
                <p>Alternatively, you can use the following verification code:</p>
                <p class="code">{}</p>
                <p>This verification link and code will expire in 24 hours.</p>
                <p>If you didn't create an account with OpenSecret, please ignore this email.</p>
                <p>Best regards,<br>The OpenSecret Team</p>
            </div>
        </body>
        </html>
        "#,
        verification_url, verification_url, verification_code
    );

    let email = CreateEmailBaseOptions::new(from_email, to, subject).with_html(&html_content);

    send_best_effort(&api_key, email).await;
    Ok(())
}

pub async fn send_platform_invite_email(
    app_mode: AppMode,
    resend_api_key: Option<String>,
    to_email: String,
    organization_name: String,
    invite_code: Uuid,
    org_id: Uuid,
) -> Result<(), EmailError> {
    if resend_api_key.is_none() {
        return Err(EmailError::ApiKeyNotFound);
    }
    let api_key = resend_api_key.expect("just checked");

    let from = from_opensecret_email(app_mode.clone());
    let to = [to_email];
    let subject = "You've Been Invited to Join an Organization on OpenSecret";

    let base_url = match app_mode {
        AppMode::Local => "http://localhost:5173",
        AppMode::Dev => "https://dev.opensecret.cloud",
        AppMode::Preview => "https://preview.opensecret.cloud",
        AppMode::Prod => "https://app.opensecret.cloud",
        AppMode::Custom(_) => "https://preview.opensecret.cloud",
    };

    let invite_url = format!("{}/invite/orgs/{}/code/{}", base_url, org_id, invite_code);

    let html_content = format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Organization Invitation - OpenSecret</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
                .button {{ display: inline-block; padding: 10px 20px; background-color: black; color: #ffffff; text-decoration: none; border-radius: 5px; }}
                .code {{ background-color: rgba(1,1,1,0.05); padding: 10px; border-radius: 5px; font-family: monospace; font-size: 16px; }}
            </style>
        </head>
        <body>
            <div class="container">
                <h1>You've Been Invited!</h1>
                <p>You've been invited to join the {} organization on OpenSecret. To accept this invitation, please click the button below:</p>
                <p>
                    <a href="{}" class="button">Accept Invitation</a>
                </p>
                <p>If the button doesn't work, you can copy and paste the following link into your browser:</p>
                <p>{}</p>
                <p>Alternatively, you can use the following invitation code:</p>
                <p class="code">{}</p>
                <p>This invitation link and code will expire in 24 hours.</p>
                <p>If you weren't expecting this invitation, you can safely ignore this email.</p>
                <p>Best regards,<br>The OpenSecret Team</p>
            </div>
        </body>
        </html>
        "#,
        maple_templates::escape_html(&organization_name),
        invite_url,
        invite_url,
        invite_code
    );

    let email = CreateEmailBaseOptions::new(from, to, subject).with_html(&html_content);

    send_best_effort(&api_key, email).await;
    Ok(())
}

fn from_opensecret_email(app_mode: AppMode) -> String {
    match app_mode {
        AppMode::Local => "local@email.opensecret.cloud".to_string(),
        AppMode::Dev => "dev@email.opensecret.cloud".to_string(),
        AppMode::Preview => "preview@email.opensecret.cloud".to_string(),
        AppMode::Prod => "hello@email.opensecret.cloud".to_string(),
        AppMode::Custom(_) => "preview@email.opensecret.cloud".to_string(),
    }
}

pub async fn send_platform_password_reset_email(
    app_state: &crate::AppState,
    resend_api_key: Option<String>,
    to_email: String,
    alphanumeric_code: String,
) -> Result<(), EmailError> {
    if resend_api_key.is_none() {
        return Err(EmailError::ApiKeyNotFound);
    }
    let api_key = resend_api_key.expect("just checked");

    let to = [to_email];
    let from_email = from_opensecret_email(app_state.app_mode.clone());
    let subject = "Reset Your OpenSecret Platform Password";

    let base_url = match app_state.app_mode {
        AppMode::Local => "http://localhost:5173",
        AppMode::Dev => "https://dev.opensecret.cloud",
        AppMode::Preview => "https://preview.opensecret.cloud",
        AppMode::Prod => "https://app.opensecret.cloud",
        AppMode::Custom(_) => "https://preview.opensecret.cloud",
    };

    let reset_url = format!(
        "{}/platform/reset-password?code={}",
        base_url, alphanumeric_code
    );

    let html_content = format!(
        r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Reset Your OpenSecret Platform Password</title>
            <style>
                body {{ font-family: ui-sans-serif,system-ui,sans-serif; }}
                .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
                h1, h2, h3 {{ font-weight: 300; }}
                .button {{ display: inline-block; padding: 10px 20px; background-color: black; color: #ffffff; text-decoration: none; border-radius: 5px; }}
                .code {{ background-color: rgba(1,1,1,0.05); padding: 10px; border-radius: 5px; font-family: monospace; font-size: 16px; }}
            </style>
        </head>
        <body>
            <div class="container">
                <h1>Password Reset Request</h1>
                <p>You recently requested to reset your password for your OpenSecret Platform account. Use the code below to complete the process:</p>
                <p class="code">{}</p>
                <p>Alternatively, you can click the button below to continue:</p>
                <p>
                    <a href="{}" class="button">Reset Password</a>
                </p>
                <p>If you did not request a password reset, please ignore this email or contact support if you have questions.</p>
                <p>This password reset link and code will expire in 24 hours.</p>
                <p>Best regards,<br>The OpenSecret Team</p>
            </div>
        </body>
        </html>
        "#,
        alphanumeric_code, reset_url
    );

    let email = CreateEmailBaseOptions::new(from_email, to, subject).with_html(&html_content);

    send_best_effort(&api_key, email).await;
    Ok(())
}

pub async fn send_platform_password_reset_confirmation_email(
    app_state: &crate::AppState,
    resend_api_key: Option<String>,
    to_email: String,
) -> Result<(), EmailError> {
    if resend_api_key.is_none() {
        return Err(EmailError::ApiKeyNotFound);
    }
    let api_key = resend_api_key.expect("just checked");

    let to = [to_email];
    let from_email = from_opensecret_email(app_state.app_mode.clone());
    let subject = "Your OpenSecret Platform Password Has Been Reset";

    let html_content = r#"
        <!DOCTYPE html>
        <html lang="en">
        <head>
            <meta charset="UTF-8">
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <title>Password Reset Confirmation</title>
            <style>
                body { font-family: ui-sans-serif,system-ui,sans-serif; }
                .container { max-width: 600px; margin: 0 auto; padding: 20px; }
                h1, h2, h3 { font-weight: 300; }
            </style>
        </head>
        <body>
            <div class="container">
                <h1>Password Reset Confirmation</h1>
                <p>Your OpenSecret Platform account password has been successfully reset.</p>
                <p>If you did not initiate this password reset, please contact us immediately at <a href="mailto:support@opensecret.cloud">support@opensecret.cloud</a>.</p>
                <p>For security reasons, we recommend that you:</p>
                <ul>
                    <li>Change your password again if you suspect any unauthorized access.</li>
                    <li>Review your account activity for any suspicious actions.</li>
                </ul>
                <p>If you have any questions or concerns, please don't hesitate to reach out to our support team.</p>
                <p>Best regards,<br>The OpenSecret Team</p>
            </div>
        </body>
        </html>
        "#.to_string();

    let email = CreateEmailBaseOptions::new(from_email, to, subject).with_html(&html_content);

    send_best_effort(&api_key, email).await;
    Ok(())
}

pub async fn send_account_deletion_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
    confirmation_code: String,
) -> Result<(), EmailError> {
    let project = email_project(app_state, project_id)?;
    let (api_key, email_settings) = get_project_email_settings(app_state, project_id)?;

    // Get organization name for the team signature
    let org = app_state.db.get_org_by_id(project.org_id).map_err(|e| {
        error!("Failed to get organization: {}", e);
        EmailError::UnknownError
    })?;

    let to = [to_email];

    let Some(message) = account_message(
        AccountEmail::AccountDeletion {
            code: &confirmation_code,
        },
        &project.name,
        &org.name,
    )?
    else {
        return Ok(());
    };

    let email = CreateEmailBaseOptions::new(
        sender(&project.name, &email_settings.send_from),
        to,
        message.subject,
    )
    .with_html(&message.html);

    let email = with_account_reply_to(email, &project.name);
    send_best_effort(&api_key, email).await;
    Ok(())
}

pub async fn send_account_deletion_confirmation_email(
    app_state: &crate::AppState,
    project_id: i32,
    to_email: String,
) -> Result<(), EmailError> {
    let project = email_project(app_state, project_id)?;
    let (api_key, email_settings) = get_project_email_settings(app_state, project_id)?;

    // Get organization name for the team signature
    let org = app_state.db.get_org_by_id(project.org_id).map_err(|e| {
        error!("Failed to get organization: {}", e);
        EmailError::UnknownError
    })?;

    let to = [to_email];

    let Some(message) = account_message(
        AccountEmail::AccountDeletionConfirmation,
        &project.name,
        &org.name,
    )?
    else {
        return Ok(());
    };

    let email = CreateEmailBaseOptions::new(
        sender(&project.name, &email_settings.send_from),
        to,
        message.subject,
    )
    .with_html(&message.html);

    let email = with_account_reply_to(email, &project.name);
    send_best_effort(&api_key, email).await;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{
        account_message, account_reply_to, maple_templates, sender, with_account_reply_to,
        AccountEmail, AccountMessage, CreateEmailBaseOptions, PasskeyEvent, PasswordResetRecovery,
        RecoveryCodeEvent,
    };

    const VERIFY_CODE: &str = "3f6c2d1e-8b4a-4c7e-9f21-5a0d7b6e4c19";
    const VERIFY_URL: &str = "https://maple.ai/verify-email/3f6c2d1e-8b4a-4c7e-9f21-5a0d7b6e4c19";
    const RESET_CODE: &str = "7KQ2M9XA";
    const DELETE_CODE: &str = "b81e4f0a-2c6d-4a93-8e57-d1f3a9c20b64";

    /// What an account email should be for Maple and for any other project.
    struct Expected {
        maple_subject: &'static str,
        maple_campaign: &'static str,
        /// The subject and pre-redesign HTML other projects get, or `None`
        /// when they don't send this email.
        other: Option<(&'static str, &'static str)>,
    }

    #[test]
    fn hosted_email_requires_an_exact_environment_tuple_and_builds_the_approved_link() {
        use super::{
            normalize_hosted_email_settings, validate_email_settings, verification_message,
            AppMode, EmailSettings,
        };
        let approved = EmailSettings {
            provider: "resend".into(),
            send_from: "hello@email.trymaple.ai".into(),
            email_verification_url: "https://trymaple.ai/verify".into(),
        };
        let dev = EmailSettings {
            provider: "resend".into(),
            send_from: "dev@email.trymaple.ai".into(),
            email_verification_url: "https://app-dev.maple.ai/verify".into(),
        };
        let legacy_dev = EmailSettings {
            provider: "resend".into(),
            send_from: "dev@email.trymaple.ai".into(),
            email_verification_url: "https://dev.secretgpt.ai/verify".into(),
        };
        validate_email_settings(&AppMode::Dev, &dev).unwrap();
        assert!(validate_email_settings(&AppMode::Dev, &legacy_dev).is_err());
        let normalized_dev = normalize_hosted_email_settings(&AppMode::Dev, legacy_dev.clone());
        assert_eq!(
            normalized_dev.email_verification_url,
            "https://app-dev.maple.ai/verify"
        );
        validate_email_settings(&AppMode::Dev, &normalized_dev).unwrap();
        let dev_message = verification_message(
            &normalized_dev,
            VERIFY_CODE.parse().unwrap(),
            "Maple",
            "OpenSecret",
        )
        .unwrap()
        .unwrap();
        assert!(dev_message
            .html
            .contains(&format!("https://app-dev.maple.ai/verify/{VERIFY_CODE}")));
        assert!(!dev_message.html.contains("dev.secretgpt.ai"));
        assert_eq!(
            normalize_hosted_email_settings(&AppMode::Prod, legacy_dev.clone())
                .email_verification_url,
            "https://dev.secretgpt.ai/verify"
        );
        assert!(validate_email_settings(&AppMode::Prod, &dev).is_err());
        assert!(validate_email_settings(&AppMode::Prod, &legacy_dev).is_err());
        validate_email_settings(&AppMode::Prod, &approved).unwrap();
        let message = verification_message(
            &approved,
            VERIFY_CODE.parse().unwrap(),
            "Maple",
            "OpenSecret",
        )
        .unwrap()
        .unwrap();
        assert!(message
            .html
            .contains(&format!("https://trymaple.ai/verify/{VERIFY_CODE}")));
        for mode in [
            AppMode::Dev,
            AppMode::Preview,
            AppMode::Custom("prod".into()),
        ] {
            assert!(validate_email_settings(&mode, &approved).is_err());
        }
        for url in [
            "https://example.com/verify",
            "https://trymaple.ai/another",
            "https://trymaple.ai/verify?next=x",
            "https://trymaple.ai/verify#fragment",
            "https://trymaple.ai:8443/verify",
            "http://trymaple.ai/verify",
            "https://trymaple.ai@example.com/verify",
        ] {
            let mut settings = approved.clone();
            settings.email_verification_url = url.into();
            assert!(validate_email_settings(&AppMode::Prod, &settings).is_err());
            validate_email_settings(&AppMode::Local, &settings).unwrap();
            let mut dev_settings = dev.clone();
            dev_settings.email_verification_url = url.into();
            let normalized = normalize_hosted_email_settings(&AppMode::Dev, dev_settings);
            assert!(validate_email_settings(&AppMode::Dev, &normalized).is_err());
        }
        let mut wrong = approved.clone();
        wrong.send_from = "other@example.com".into();
        assert!(validate_email_settings(&AppMode::Prod, &wrong).is_err());
        wrong = approved;
        wrong.provider = "other".into();
        assert!(validate_email_settings(&AppMode::Prod, &wrong).is_err());
    }

    /// Recovery notifications have separate event and project coverage below.
    /// Existing account emails, with the values used by the legacy snapshots.
    fn every_account_email() -> Vec<(AccountEmail<'static>, Expected)> {
        [
            AccountEmail::Welcome,
            AccountEmail::Verification {
                url: VERIFY_URL,
                code: VERIFY_CODE,
            },
            AccountEmail::PasswordReset { code: RESET_CODE },
            AccountEmail::PasswordResetConfirmation {
                recovery: PasswordResetRecovery::Removed {
                    passkeys_removed: false,
                },
            },
            AccountEmail::AccountDeletion { code: DELETE_CODE },
            AccountEmail::AccountDeletionConfirmation,
        ]
        .into_iter()
        .map(|email| {
            let expected = match email {
                AccountEmail::Welcome => Expected {
                    maple_subject: "Welcome to Maple",
                    maple_campaign: "welcome",
                    other: None,
                },
                AccountEmail::Verification { .. } => Expected {
                    maple_subject: "Verify your Maple account",
                    maple_campaign: "verify-email",
                    other: Some((
                        "Verify Your Other Account",
                        include_str!("email/non_maple_snapshots/verification.json"),
                    )),
                },
                AccountEmail::PasswordReset { .. } => Expected {
                    maple_subject: "Reset your Maple password",
                    maple_campaign: "password-reset",
                    other: Some((
                        "Reset Your Other Password",
                        include_str!("email/non_maple_snapshots/password_reset.json"),
                    )),
                },
                AccountEmail::PasswordResetConfirmation { .. } => Expected {
                    maple_subject: "Your Maple password was changed",
                    maple_campaign: "password-changed",
                    other: Some((
                        "Your Other Password Has Been Reset",
                        include_str!("email/non_maple_snapshots/password_reset_confirmation.json"),
                    )),
                },
                AccountEmail::RecoveryCodeChange { .. } => {
                    unreachable!("tested by recovery_notifications_cover_each_event")
                }
                AccountEmail::PasskeyChange { .. } => {
                    unreachable!("tested by passkey_notifications_cover_each_event")
                }
                AccountEmail::AccountDeletion { .. } => Expected {
                    maple_subject: "Confirm your Maple account deletion",
                    maple_campaign: "delete-account",
                    other: Some((
                        "Account Deletion Request for Your Other Account",
                        include_str!("email/non_maple_snapshots/account_deletion.json"),
                    )),
                },
                AccountEmail::AccountDeletionConfirmation => Expected {
                    maple_subject: "Your Maple account has been deleted",
                    maple_campaign: "account-deleted",
                    other: Some((
                        "Your Other Account Has Been Deleted",
                        include_str!(
                            "email/non_maple_snapshots/account_deletion_confirmation.json"
                        ),
                    )),
                },
            };
            (email, expected)
        })
        .collect()
    }

    fn maple_message(email: AccountEmail<'_>) -> AccountMessage {
        account_message(email, "Maple", "OpenSecret")
            .expect("Maple account email renders")
            .expect("Maple sends every account email")
    }

    #[test]
    fn recovery_notifications_cover_each_event() {
        for (event, title, detail) in [
            (
                RecoveryCodeEvent::Enrolled,
                "Recovery code enabled",
                "A recovery code was created",
            ),
            (
                RecoveryCodeEvent::Rotated,
                "Recovery code replaced",
                "Your previous code no longer works",
            ),
            (
                RecoveryCodeEvent::Disabled,
                "Recovery code disabled",
                "resetting your password will delete your encrypted data",
            ),
        ] {
            for (project, org, support) in [
                ("Maple", "OpenSecret", "support@maple.ai"),
                ("Other", "Other Org", "support@opensecret.cloud"),
            ] {
                let message =
                    account_message(AccountEmail::RecoveryCodeChange { event }, project, org)
                        .unwrap()
                        .unwrap();
                assert_eq!(
                    message.subject,
                    format!("{title} for your {project} account")
                );
                assert!(message.html.contains(detail));
                assert!(
                    message.html.contains("If you did not") || message.html.contains("Wasn't you?")
                );
                assert!(message.html.contains(&format!("mailto:{support}")));
                assert!(!message.html.contains("{{"));
                if project == "Maple" {
                    assert!(message.html.contains("tile-reset-done.png"));
                    assert!(message.html.contains("The Maple team"));
                    assert!(!message.html.contains("opensecret.cloud"));
                    assert!(!message.html.contains("trymaple.ai"));
                }
            }
        }
    }

    #[test]
    fn reset_confirmations_report_removed_passkeys() {
        use chrono::Datelike;
        let recovered = PasswordResetRecovery::Used {
            passkeys_removed: true,
        };
        let destructive = PasswordResetRecovery::Removed {
            passkeys_removed: true,
        };
        for (project, recovery, snapshot) in [
            (
                "Maple",
                recovered,
                include_str!("email/reset_snapshots/maple_recovered.json"),
            ),
            (
                "Maple",
                destructive,
                include_str!("email/reset_snapshots/maple_destructive.json"),
            ),
            (
                "Other",
                recovered,
                include_str!("email/reset_snapshots/other_recovered.json"),
            ),
            (
                "Other",
                destructive,
                include_str!("email/reset_snapshots/other_destructive.json"),
            ),
        ] {
            let message = account_message(
                AccountEmail::PasswordResetConfirmation { recovery },
                project,
                "Acme Org",
            )
            .unwrap()
            .unwrap();
            let expected = serde_json::from_str::<String>(snapshot).unwrap();
            let year = chrono::Utc::now().year().to_string();
            assert_eq!(message.html, expected.replace("{{YEAR}}", &year));
        }
    }

    #[test]
    fn reset_confirmations_distinguish_recovery_use_from_removal() {
        for project in ["Maple", "Other"] {
            let render = |recovery| {
                account_message(
                    AccountEmail::PasswordResetConfirmation { recovery },
                    project,
                    "Other Org",
                )
                .unwrap()
                .unwrap()
            };
            let used = render(PasswordResetRecovery::Used {
                passkeys_removed: false,
            });
            assert!(used.html.contains("recovery code was used"));
            assert!(used.html.contains("encrypted data was preserved"));
            assert!(used.html.contains("same recovery code still works"));
            assert!(used
                .html
                .contains("Reset your password using your recovery code"));
            assert!(used.html.contains("access to your account email"));
            assert!(used
                .html
                .contains("Contact support if you cannot regain access"));
            assert!(!used.html.contains("Change your password again"));
            assert!(!used.html.contains("changing your password again"));
            assert!(!used.html.contains("This reset deleted"));
            let removed = render(PasswordResetRecovery::Removed {
                passkeys_removed: false,
            });
            if project == "Maple" {
                for message in [&used, &removed] {
                    assert!(message.html.contains("mailto:support@maple.ai"));
                    assert!(!message.html.contains("trymaple.ai"));
                }
            }
            assert!(removed
                .html
                .contains("This reset deleted your encrypted data"));
            assert!(removed.html.contains("removed any recovery code"));
            assert!(removed
                .html
                .contains("previous recovery code no longer works"));
            assert!(!removed.html.contains("same recovery code still works"));
        }
    }

    #[test]
    fn recovery_notifications_escape_project_and_team_names() {
        let message = account_message(
            AccountEmail::RecoveryCodeChange {
                event: RecoveryCodeEvent::Enrolled,
            },
            "<Project & Co>",
            "<Team & Co>",
        )
        .unwrap()
        .unwrap();
        assert!(message.html.contains("&lt;Project &amp; Co&gt;"));
        assert!(message.html.contains("&lt;Team &amp; Co&gt;"));
        assert!(!message.html.contains("<Project"));
        assert!(!message.html.contains("<Team"));
    }

    #[test]
    fn passkey_notifications_cover_each_event() {
        for (event, title, detail) in [
            (
                PasskeyEvent::Enrolled,
                "Passkey added",
                "A passkey was added to your account",
            ),
            (
                PasskeyEvent::Removed,
                "Passkey removed",
                "Your remaining passkeys still protect your account",
            ),
            (
                PasskeyEvent::Disabled,
                "Two-factor authentication disabled",
                "Your last passkey was removed",
            ),
        ] {
            for (project, org, support) in [
                ("Maple", "OpenSecret", "support@maple.ai"),
                ("Other", "Other Org", "support@opensecret.cloud"),
            ] {
                let message = account_message(AccountEmail::PasskeyChange { event }, project, org)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    message.subject,
                    format!("{title} for your {project} account")
                );
                assert!(message.html.contains(detail));
                assert!(
                    message.html.contains("If you did not") || message.html.contains("Wasn't you?")
                );
                assert!(message.html.contains(&format!("mailto:{support}")));
                assert!(!message.html.contains("{{"));
                if project == "Maple" {
                    assert!(message.html.contains("tile-reset-done.png"));
                    assert!(message.html.contains("The Maple team"));
                    assert!(!message.html.contains("opensecret.cloud"));
                    assert!(!message.html.contains("trymaple.ai"));
                }
            }
        }
    }

    #[test]
    fn passkey_notifications_escape_project_and_team_names() {
        let message = account_message(
            AccountEmail::PasskeyChange {
                event: PasskeyEvent::Enrolled,
            },
            "<Project & Co>",
            "<Team & Co>",
        )
        .unwrap()
        .unwrap();
        assert!(message.html.contains("&lt;Project &amp; Co&gt;"));
        assert!(message.html.contains("&lt;Team &amp; Co&gt;"));
        assert!(!message.html.contains("<Project"));
        assert!(!message.html.contains("<Team"));
    }

    #[test]
    fn maple_projects_get_the_redesigned_emails() {
        assert_eq!(account_reply_to("Maple"), Some("support@maple.ai"));
        for (email, expected) in every_account_email() {
            let message = maple_message(email);
            assert_eq!(message.subject, expected.maple_subject);
            let html = &message.html;
            assert!(html.starts_with("<!DOCTYPE html>"));
            assert!(html.contains(&format!("{}wordmark.png", maple_templates::ASSET_BASE)));
            assert!(html.contains("support@maple.ai"));
            assert!(!html.contains("trymaple.ai"));
            assert!(!html.contains("OpenSecret") && !html.contains("opensecret.cloud"));
            assert!(!html.contains("{{") && !html.contains("}}"));
            if !matches!(email, AccountEmail::Welcome) {
                assert!(html.contains("The Maple team"), "{}", message.subject);
            }
        }
    }

    #[test]
    fn other_projects_keep_their_legacy_emails() {
        assert_eq!(sender("Other", "hi@acme.test"), "Other <hi@acme.test>");
        assert_eq!(account_reply_to("Other"), None);
        for (email, expected) in every_account_email() {
            let message =
                account_message(email, "Other", "Acme Org").expect("original email renders");
            match expected.other {
                None => assert!(message.is_none()),
                Some((subject, snapshot)) => {
                    let message = message.expect("other projects send this email");
                    assert_eq!(message.subject, subject);
                    assert_eq!(
                        message.html,
                        serde_json::from_str::<String>(snapshot).unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn maple_email_links_images_and_font() {
        let welcome = maple_message(AccountEmail::Welcome).html;
        assert!(welcome.contains("href=\"https://app.maple.ai\""));
        assert!(welcome.contains("<a href=\"https://maple.ai\"><img"));
        for href in [
            "https://maple.ai/pricing?utm_source=email&amp;utm_medium=email&amp;utm_campaign=welcome&amp;utm_content=see-plans",
            "https://maple.ai/downloads?utm_source=email&amp;utm_medium=email&amp;utm_campaign=welcome&amp;utm_content=download-app",
            "https://maple.ai/research?utm_source=email&amp;utm_medium=email&amp;utm_campaign=welcome&amp;utm_content=details",
            "https://maple.ai/docs/proxy?utm_source=email&amp;utm_medium=email&amp;utm_campaign=welcome&amp;utm_content=proxy-docs",
        ] {
            assert!(welcome.contains(&format!("href=\"{href}\"")), "{href}");
        }
        assert!(welcome.contains("href=\"https://github.com/MaplePrivacyLabs/Maple\""));
        assert!(!welcome.contains("research#download"));
        assert!(!welcome.contains("research#pricing"));
        assert!(!welcome.contains("OpenSecretCloud/Maple"));
        assert!(welcome.contains("class=\"ink\" src=\"https://img.maple.ai/email/research-laptop.jpg\" width=\"536\" alt=\"Maple Research open on a laptop\""));
        assert!(welcome.contains("app-icon.png\" width=\"48\" height=\"48\" alt=\"\""));
        assert!(welcome.contains("footer-watermark-light.png\" width=\"600\" alt=\"\""));
        assert!(welcome.contains("footer-watermark-dark.png\" width=\"600\" alt=\"\""));
        assert!(welcome.contains("601 Congress Ave, Suite 250, Austin, TX 78701"));
        assert!(welcome.contains("https://img.maple.ai/email/tile-welcome.png"));
        assert!(!welcome.contains("tracking"));

        for (email, expected) in every_account_email() {
            let html = maple_message(email).html;
            let campaign = expected.maple_campaign;
            for (url, content) in [
                ("https://maple.ai", "footer-home"),
                ("https://app.maple.ai/privacy", "footer-privacy"),
            ] {
                let href = format!(
                    "href=\"{url}?utm_source=email&amp;utm_medium=email&amp;utm_campaign={campaign}&amp;utm_content={content}\""
                );
                assert!(html.contains(&href), "{href}");
            }
            let tagged = if matches!(email, AccountEmail::Welcome) {
                6
            } else {
                2
            };
            assert_eq!(html.matches("utm_campaign=").count(), tagged);
            assert!(!html.contains("mailto:support@maple.ai?utm_"));
            assert!(!html.contains("x.com/trymapleai?utm_"));
            assert!(!html.contains("MaplePrivacyLabs/Maple?utm_"));
            assert!(!html.contains(&format!("{VERIFY_URL}?utm_")));

            // Images and the font load only from Maple's asset host.
            assert!(!html.contains("googleapis") && !html.contains("gstatic"));
            assert!(html.contains(&format!(
                "src: url('{}manrope-variable.woff2') format('woff2')",
                maple_templates::ASSET_BASE
            )));
            for src in html.split("src=\"").skip(1) {
                assert!(src.starts_with(maple_templates::ASSET_BASE), "{src}");
            }
        }
    }

    #[test]
    fn codes_stay_out_of_subjects_and_preview_text() {
        // Inboxes, lock screens and watches show the subject and the hidden
        // preview text, so a code may only appear in the message itself.
        for (email, code) in [
            (AccountEmail::PasswordReset { code: RESET_CODE }, RESET_CODE),
            (
                AccountEmail::AccountDeletion { code: DELETE_CODE },
                DELETE_CODE,
            ),
        ] {
            let message = maple_message(email);
            assert!(!message.subject.contains(code));
            assert_eq!(message.html.matches(code).count(), 1, "{code}");
        }
        // The verification code is also part of the verification link.
        let message = maple_message(AccountEmail::Verification {
            url: VERIFY_URL,
            code: VERIFY_CODE,
        });
        assert!(!message.subject.contains(VERIFY_CODE));
        assert_eq!(
            message.html.matches(VERIFY_CODE).count(),
            1 + message.html.matches(VERIFY_URL).count()
        );
    }

    #[test]
    fn account_mail_keeps_sender_reply_to_and_html_payload() {
        let maple = maple_message(AccountEmail::Welcome);
        let email = CreateEmailBaseOptions::new(
            sender("Maple", "hello@email.maple.ai"),
            ["you@example.com"],
            maple.subject,
        )
        .with_html(&maple.html)
        .with_scheduled_at("2026-10-08T19:15:00Z");
        let payload = serde_json::to_value(with_account_reply_to(email, "Maple")).unwrap();
        assert_eq!(payload["from"], "Maple <hello@email.maple.ai>");
        assert_eq!(payload["to"], serde_json::json!(["you@example.com"]));
        assert_eq!(payload["reply_to"], serde_json::json!(["support@maple.ai"]));
        assert!(payload["html"]
            .as_str()
            .unwrap()
            .starts_with("<!DOCTYPE html>"));
        assert_eq!(payload["scheduled_at"], "2026-10-08T19:15:00Z");
        assert!(payload.get("text").is_none());
    }

    #[test]
    fn maple_html_escapes_dynamic_values_in_text_and_attributes() {
        let hostile = "<Org \"x\" & '{{TEAM}}'>";
        let url = "https://example.test/path?x=\"<>&";
        let msg = maple_templates::render(
            AccountEmail::Verification { url, code: hostile },
            hostile,
            hostile,
            "help@example.test",
        )
        .unwrap();
        assert!(msg
            .html
            .contains("&lt;Org &quot;x&quot; &amp; &#x27;{{TEAM}}&#x27;&gt;"));
        assert!(msg
            .html
            .contains("href=\"https://example.test/path?x=&quot;&lt;&gt;&amp;\""));
        assert!(!msg.html.contains(hostile));
        assert!(!msg.html.contains(url));
        assert!(!msg.html.contains("<Org"));
    }

    #[test]
    fn project_mail_is_sent_under_the_project_name() {
        assert_eq!(
            sender("Maple", "hello@email.maple.ai"),
            "Maple <hello@email.maple.ai>"
        );
        assert_eq!(
            sender("Acme, Inc.", "hi@acme.test"),
            "Acme Inc <hi@acme.test>"
        );
        assert_eq!(
            sender("Evil\r\nBcc: x@y.z <a>", "hi@acme.test"),
            "EvilBcc xyz a <hi@acme.test>"
        );
        assert_eq!(sender("<>", "hi@acme.test"), "hi@acme.test");
    }

    pub(crate) async fn spawn_mock_resend(router: axum::Router) -> String {
        let _ = crate::http_client::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn resend_client_sends_required_user_agent_auth_and_validates_id() {
        use axum::{
            extract::State,
            http::{header, HeaderMap, StatusCode},
            routing::post,
            Json, Router,
        };
        use std::sync::{Arc, Mutex};

        type CapturedRequest = Arc<Mutex<Option<(String, String, serde_json::Value)>>>;
        let captured: CapturedRequest = Arc::new(Mutex::new(None));
        let app = Router::new()
            .route(
                "/emails",
                post(
                    |State(captured): State<CapturedRequest>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let Some(ua) = headers
                            .get(header::USER_AGENT)
                            .and_then(|v| v.to_str().ok())
                            .filter(|v| !v.trim().is_empty())
                        else {
                            return (
                                StatusCode::FORBIDDEN,
                                Json(serde_json::json!({"message": "Missing User-Agent"})),
                            );
                        };
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_owned();
                        *captured.lock().unwrap() = Some((ua.to_owned(), auth, body));
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({"id": "re_test_123"})),
                        )
                    },
                ),
            )
            .with_state(captured.clone());

        let base_url = spawn_mock_resend(app).await;
        let client = super::Resend::with_base_url("re_secret_key", base_url);
        let email = CreateEmailBaseOptions::new(
            "Maple <hello@email.maple.ai>",
            ["user@example.test"],
            "Verify your email",
        )
        .with_html("<p>Code: 123456</p>")
        .with_reply("support@maple.ai")
        .with_scheduled_at("2026-10-08T19:15:00Z");

        let id = client.emails.send(email).await.unwrap();
        assert_eq!(id, "re_test_123");

        let (ua, auth, payload) = captured.lock().unwrap().take().unwrap();
        assert_eq!(ua, super::RESEND_USER_AGENT);
        assert_eq!(auth, "Bearer re_secret_key");
        assert_eq!(payload["from"], "Maple <hello@email.maple.ai>");
        assert_eq!(payload["to"], serde_json::json!(["user@example.test"]));
        assert_eq!(payload["subject"], "Verify your email");
        assert_eq!(payload["html"], "<p>Code: 123456</p>");
        assert_eq!(payload["reply_to"], serde_json::json!(["support@maple.ai"]));
        assert_eq!(payload["scheduled_at"], "2026-10-08T19:15:00Z");
    }

    #[tokio::test]
    async fn resend_client_rejects_malformed_acks_errors_and_redirects() {
        use axum::{
            http::{header, StatusCode},
            routing::post,
            Router,
        };
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        for (name, body) in [
            ("empty body", ""),
            ("invalid json", "not-json"),
            ("missing id", "{}"),
            ("blank id", r#"{"id":"   "}"#),
        ] {
            let body = body.to_owned();
            let app = Router::new().route(
                "/emails",
                post(move || {
                    let body = body.clone();
                    async move { (StatusCode::OK, body) }
                }),
            );
            let base_url = spawn_mock_resend(app).await;
            let client = super::Resend::with_base_url("re_secret_key", base_url);
            let err = client
                .emails
                .send(CreateEmailBaseOptions::new(
                    "Maple <hello@email.maple.ai>",
                    ["private-user@example.test"],
                    "Test",
                ))
                .await
                .unwrap_err();
            assert!(
                !err.contains("private-user@example.test"),
                "{name}: error leaked recipient: {err}"
            );
        }

        // HTTP 403 must fail without leaking provider response body or recipient.
        let forbidden_app = Router::new().route(
            "/emails",
            post(|| async { (StatusCode::FORBIDDEN, "provider-secret-detail") }),
        );
        let forbidden_url = spawn_mock_resend(forbidden_app).await;
        let err = super::Resend::with_base_url("re_secret_key", forbidden_url)
            .emails
            .send(CreateEmailBaseOptions::new(
                "Maple <hello@email.maple.ai>",
                ["private-user@example.test"],
                "Test",
            ))
            .await
            .unwrap_err();
        assert_eq!(err, "Resend API returned HTTP 403");

        // Redirects must not be followed (protects Bearer credentials).
        let redirect_target_hit = Arc::new(AtomicBool::new(false));
        let hit_clone = redirect_target_hit.clone();
        let redirect_app = Router::new()
            .route(
                "/emails",
                post(|| async {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, "/redirected")],
                        "",
                    )
                }),
            )
            .route(
                "/redirected",
                post(move || {
                    let hit = hit_clone.clone();
                    async move {
                        hit.store(true, Ordering::SeqCst);
                        (StatusCode::OK, r#"{"id":"re_stolen"}"#)
                    }
                }),
            );
        let redirect_url = spawn_mock_resend(redirect_app).await;
        let err = super::Resend::with_base_url("re_secret_key", redirect_url)
            .emails
            .send(CreateEmailBaseOptions::new(
                "Maple <hello@email.maple.ai>",
                ["user@example.test"],
                "Test",
            ))
            .await
            .unwrap_err();
        assert_eq!(err, "Resend API returned HTTP 307");
        assert!(!redirect_target_hit.load(Ordering::SeqCst));
    }
}
