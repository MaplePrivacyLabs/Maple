mod common;

use maple_sdk::Result;
use uuid::Uuid;

#[tokio::test]
async fn test_user_profile_api() -> Result<()> {
    // Load environment variables from .env.local in SDK root
    let env_path = std::path::Path::new("../.env.local");
    if env_path.exists() {
        dotenvy::from_path(env_path).ok();
    }

    let base_url = std::env::var("VITE_OPEN_SECRET_API_URL")
        .unwrap_or_else(|_| "http://localhost:3000".to_string());
    let client_id = std::env::var("VITE_TEST_CLIENT_ID")
        .ok()
        .and_then(|id| Uuid::parse_str(&id).ok())
        .expect("VITE_TEST_CLIENT_ID must be set in .env.local");

    let test_email = std::env::var("VITE_TEST_EMAIL").expect("VITE_TEST_EMAIL must be set");
    let test_password =
        std::env::var("VITE_TEST_PASSWORD").expect("VITE_TEST_PASSWORD must be set");

    // Create client and login
    let client = common::new_test_client(base_url)?;
    client.perform_attestation_handshake().await?;

    // Try to login, register if it fails
    let _ = match client
        .login(test_email.clone(), test_password.clone(), client_id)
        .await
    {
        Ok(response) => response,
        Err(_) => {
            client
                .register(test_email.clone(), test_password, client_id, None)
                .await?
        }
    };

    // Test get_user endpoint
    let user_response = client.get_user().await?;
    assert_eq!(user_response.user.email, Some(test_email));
    println!("✓ User profile retrieved successfully");

    Ok(())
}

#[tokio::test]
async fn test_third_party_token() -> Result<()> {
    // Load environment variables
    let env_path = std::path::Path::new("../.env.local");
    if env_path.exists() {
        dotenvy::from_path(env_path).ok();
    }

    let base_url = std::env::var("VITE_OPEN_SECRET_API_URL")
        .unwrap_or_else(|_| "http://localhost:3000".to_string());
    let client_id = std::env::var("VITE_TEST_CLIENT_ID")
        .ok()
        .and_then(|id| Uuid::parse_str(&id).ok())
        .expect("VITE_TEST_CLIENT_ID must be set");

    let test_email = std::env::var("VITE_TEST_EMAIL").expect("VITE_TEST_EMAIL must be set");
    let test_password =
        std::env::var("VITE_TEST_PASSWORD").expect("VITE_TEST_PASSWORD must be set");

    // Create client and login with email user (third party tokens may require email user)
    let client = common::new_test_client(base_url)?;
    client.perform_attestation_handshake().await?;

    let _ = match client
        .login(test_email.clone(), test_password.clone(), client_id)
        .await
    {
        Ok(response) => response,
        Err(_) => {
            client
                .register(test_email, test_password, client_id, None)
                .await?
        }
    };

    // Test without audience
    let token_no_audience = client.generate_third_party_token(None).await?;
    assert!(!token_no_audience.token.is_empty());
    println!("✓ Third party token generated without audience");

    // Test with valid audience
    let valid_audience = "https://billing-dev.opensecret.cloud".to_string();
    let token_with_audience = client
        .generate_third_party_token(Some(valid_audience))
        .await?;
    assert!(!token_with_audience.token.is_empty());
    println!("✓ Third party token generated with audience");

    Ok(())
}
