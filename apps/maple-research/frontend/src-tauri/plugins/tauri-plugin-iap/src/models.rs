use serde::{Deserialize, Serialize};

// Intentionally no Debug: signed transactions are sensitive and must not be logged.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedTransaction {
    pub transaction_id: String,
    pub original_transaction_id: String,
    pub product_id: String,
    #[serde(default)]
    pub is_auto_renewable: bool,
    pub jws: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit_environment: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum PurchaseOutcome {
    Success { transaction: SignedTransaction },
    Pending,
    Cancelled,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedTransactionsResponse {
    pub transactions: Vec<SignedTransaction>,
    pub unfinished_transaction_ids: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorefrontResponse {
    pub country_code: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Product {
    pub product_id: String,
    pub title: String,
    pub description: String,
    pub formatted_price: String,
    pub price_currency_code: String,
    pub is_consumable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_environment: Option<String>,
    pub subscription_period: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ProductsResponse {
    pub products: Vec<Product>,
}

#[cfg(any(test, target_os = "ios"))]
pub(crate) fn valid_transaction_id(value: &str) -> bool {
    value
        .parse::<u64>()
        .is_ok_and(|number| number.to_string() == value)
}

#[cfg(target_os = "ios")]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProductsRequest {
    pub product_ids: Vec<String>,
}
#[cfg(target_os = "ios")]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PurchaseRequest {
    pub product_id: String,
    pub app_account_token: String,
}
#[cfg(target_os = "ios")]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FinishRequest {
    pub transaction_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credit_products_keep_the_storefront_price_and_have_no_subscription_period() {
        let value = serde_json::json!({
            "products": [{
                "productId": "cloud.opensecret.maple.dev.credits.20000",
                "title": "20,000 Maple credits",
                "description": "One-time purchase",
                "formattedPrice": "22,90 €",
                "priceCurrencyCode": "EUR",
                "isConsumable": true,
                "appEnvironment": "Sandbox",
                "subscriptionPeriod": null
            }]
        });
        let catalog: ProductsResponse = serde_json::from_value(value.clone()).unwrap();
        assert!(catalog.products[0].is_consumable);
        assert!(catalog.products[0].subscription_period.is_none());
        assert_eq!(serde_json::to_value(catalog).unwrap(), value);
    }

    #[test]
    fn carries_verified_credit_environment_and_exact_id_across_ios_ipc() {
        let transaction = serde_json::json!({
            "transactionId":"18446744073709551615", "originalTransactionId":"18446744073709551615",
            "productId":"cloud.opensecret.maple.dev.credits.20000", "isAutoRenewable":false,
            "creditEnvironment":"Sandbox", "jws":"fixture"
        });
        let sale = serde_json::json!({"status":"success","transaction":transaction});
        let parsed: PurchaseOutcome = serde_json::from_value(sale.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), sale);
        let queue = serde_json::json!({"transactions":[transaction],"unfinishedTransactionIds":["18446744073709551615"]});
        let parsed: SignedTransactionsResponse = serde_json::from_value(queue.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), queue);
    }

    #[test]
    fn only_explicit_auto_renewable_metadata_identifies_a_subscription() {
        let mut value = serde_json::json!({
            "transactionId":"12", "originalTransactionId":"1", "productId":"pro", "jws":"fixture"
        });
        let unknown: SignedTransaction = serde_json::from_value(value.clone()).unwrap();
        assert!(!unknown.is_auto_renewable);
        value["isAutoRenewable"] = true.into();
        let sub: SignedTransaction = serde_json::from_value(value.clone()).unwrap();
        assert!(sub.is_auto_renewable);
        assert_eq!(serde_json::to_value(sub).unwrap(), value);
    }

    #[test]
    fn transaction_identifiers_preserve_full_unsigned_precision() {
        let response: SignedTransactionsResponse = serde_json::from_value(serde_json::json!({
            "transactions": [{"transactionId":"18446744073709551615", "originalTransactionId":"9007199254740993", "productId":"pro", "jws":"fixture"}],
            "unfinishedTransactionIds": ["18446744073709551615"]
        })).unwrap();
        assert_eq!(
            response.transactions[0].transaction_id,
            "18446744073709551615"
        );
        assert_eq!(
            serde_json::to_value(response).unwrap()["transactions"][0]["originalTransactionId"],
            "9007199254740993"
        );
        assert!(valid_transaction_id("18446744073709551615"));
        assert!(valid_transaction_id("0"));
        for invalid in [
            "01",
            "+1",
            "-1",
            "1.0",
            "1e2",
            " 1",
            "",
            "18446744073709551616",
        ] {
            assert!(!valid_transaction_id(invalid), "accepted {invalid}");
        }
    }

    #[test]
    fn pending_and_cancelled_do_not_require_or_fabricate_a_transaction() {
        for status in ["pending", "cancelled"] {
            let outcome: PurchaseOutcome =
                serde_json::from_value(serde_json::json!({"status":status})).unwrap();
            assert_eq!(
                serde_json::to_value(outcome).unwrap(),
                serde_json::json!({"status":status})
            );
        }
        assert!(
            serde_json::from_value::<PurchaseOutcome>(serde_json::json!({"status":"success"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<PurchaseOutcome>(serde_json::json!({"status":"unknown"}))
                .is_err()
        );
    }
}
