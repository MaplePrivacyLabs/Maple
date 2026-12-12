use maple_sdk::{OpenSecretClient, Result};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize the client
    let client = OpenSecretClient::new("http://localhost:3000")?;

    // Your client ID - either set VITE_TEST_CLIENT_ID env var or replace the string below
    let client_id = std::env::var("VITE_TEST_CLIENT_ID")
        .ok()
        .and_then(|id| Uuid::parse_str(&id).ok())
        .or_else(|| Uuid::parse_str("your-client-id-here").ok())
        .expect("Please set VITE_TEST_CLIENT_ID environment variable or replace 'your-client-id-here' with a valid UUID");

    println!("🔐 OpenSecret SDK - API Usage Examples\n");

    // Step 1: Establish secure session
    println!("1️⃣  Establishing secure session...");
    client.perform_attestation_handshake().await?;
    println!("   ✓ Secure session established\n");

    // Step 2: Authentication
    println!("2️⃣  Authentication");
    let email = "demo@example.com";
    let password = "secure_password_123";

    // Try to login, register if user doesn't exist
    match client
        .login(email.to_string(), password.to_string(), client_id)
        .await
    {
        Ok(response) => {
            println!("   ✓ Logged in as existing user");
            println!("   User ID: {}", response.id);
        }
        Err(_) => {
            println!("   User not found, registering...");
            let response = client
                .register(
                    email.to_string(),
                    password.to_string(),
                    client_id,
                    Some("Demo User".to_string()),
                )
                .await?;
            println!("   ✓ Registered new user");
            println!("   User ID: {}", response.id);
        }
    }
    println!();

    // Step 3: Get User Profile
    println!("3️⃣  User Profile");
    let user = client.get_user().await?;
    println!("   Email: {:?}", user.user.email);
    println!("   Verified: {}", user.user.email_verified);
    println!("   Method: {:?}", user.user.login_method);
    println!("   Created: {}", user.user.created_at);
    println!();

    // Step 4: Third-Party Tokens
    println!("4️⃣  Third-Party Token Generation");

    // Generate token without audience
    let token = client.generate_third_party_token(None).await?;
    println!("   ✓ Generated token: {}...", &token.token[..30]);

    // Generate token for specific service
    let audience = "https://api.example.com";
    let scoped_token = client
        .generate_third_party_token(Some(audience.to_string()))
        .await?;
    println!(
        "   ✓ Token for {}: {}...",
        audience,
        &scoped_token.token[..30]
    );
    println!();

    // Step 5: Session Management
    println!("5️⃣  Session Management");

    // Refresh access token
    println!("   Refreshing tokens...");
    client.refresh_token().await?;
    println!("   ✓ Tokens refreshed");

    // Get current session info
    if let Some(session_id) = client.get_session_id()? {
        println!("   Session ID: {}", session_id);
    }

    if let Some(access_token) = client.get_access_token()? {
        println!("   Access Token: {}...", &access_token[..20]);
    }

    // Logout
    println!("   Logging out...");
    client.logout().await?;
    println!("   ✓ Logged out successfully");
    println!();

    println!("✅ All API examples completed successfully!");
    println!("\n📚 For more information, visit: https://docs.opensecret.cloud");

    Ok(())
}
