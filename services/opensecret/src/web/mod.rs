pub mod attestation_routes;
pub(crate) mod dev_spend_gate;
pub(crate) mod email_verification_gate;
pub mod encryption_middleware;
mod health_routes;
pub mod login_routes;
pub(crate) mod managed_host_routes;
pub(crate) mod model_request_policy;
mod native_handoff_routes;
mod oauth_routes;
pub(crate) mod openai;
pub mod openai_auth;
pub(crate) mod passkey_routes;
pub(crate) mod password_policy;
pub mod platform;
pub mod protected_routes;
pub mod provider_error;
pub(crate) mod rate_limit;
pub(crate) mod remote;
pub mod responses;
pub(crate) mod system_one;
pub(crate) mod transcription;
pub mod web_routes;
pub(crate) mod web_safety;

pub use health_routes::router as health_routes;
pub(crate) use health_routes::{
    decrement_in_flight_first_enrollments, increment_in_flight_first_enrollments,
};
pub use login_routes::router as login_routes;
pub(crate) use managed_host_routes::router as managed_host_routes;
pub(crate) use native_handoff_routes::router as native_handoff_routes;
pub use oauth_routes::router as oauth_routes;
pub use openai::models_router as openai_models_routes;
pub use openai::router as openai_routes;
pub(crate) use passkey_routes::router as passkey_routes;
pub use platform::router as platform_routes;
pub use protected_routes::host_safe_router as protected_host_safe_routes;
pub use protected_routes::recovery_router;
pub use protected_routes::router as protected_routes;
pub use responses::conversation_projects_router as conversation_projects_routes;
pub use responses::conversations_router as conversations_routes;
pub use responses::instructions_router as instructions_routes;
pub use responses::responses_router as responses_routes;
pub use system_one::router as system_one_routes;
pub use web_routes::router as web_routes;

pub use platform::login_routes as platform_login_routes;
