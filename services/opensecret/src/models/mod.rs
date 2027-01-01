pub mod account_deletion;
pub mod app_data_migrations;
pub mod auth_sessions;
pub mod email_verification;
pub mod enclave_secrets;
pub mod invite_codes;
pub mod oauth;
pub mod org_memberships;
pub mod org_project_secrets;
pub mod org_projects;
pub mod orgs;
pub mod password_reset;
pub mod platform_email_verification;
pub mod platform_invite_codes;
pub mod platform_password_reset;
pub mod platform_users;
pub mod project_settings;
pub mod remote_enrollment;
pub mod response_compaction;
pub mod responses;
pub mod schema;
pub mod token_usage;
pub mod user_api_keys;
pub mod user_passkeys;
pub mod user_seed_wrappings;
pub mod users;

// PostgreSQL scalar functions shared by the bounded model readers. Readers
// wrap columns in `CASE WHEN <bound> THEN <column> END` so PostgreSQL
// substitutes NULL for an oversized value instead of transferring it, and
// the model fails closed on the NULL.
diesel::define_sql_function! {
    fn octet_length(value: diesel::sql_types::Binary) -> diesel::sql_types::Integer;
}
diesel::define_sql_function! {
    fn char_length(value: diesel::sql_types::Text) -> diesel::sql_types::Integer;
}
diesel::define_sql_function! {
    fn cardinality(
        value: diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>,
    ) -> diesel::sql_types::Integer;
}
