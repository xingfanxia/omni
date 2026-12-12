//! The current embedding model from an encrypted provider config. A test binary
//! of its own because it sets ENCRYPTION_KEY / ENCRYPTION_SALT, which the
//! library's encryption unit tests change concurrently.

use serde_json::json;
use shared::db::repositories::embedding_provider::model_from_config;
use shared::encryption::EncryptionService;

#[test]
fn encrypted_config_names_its_model_only_with_the_right_key() {
    // SAFETY: the only test in this binary, so no other thread reads the environment.
    unsafe {
        std::env::set_var(
            "ENCRYPTION_KEY",
            "test_master_key_that_is_long_enough_32_chars",
        );
        std::env::set_var("ENCRYPTION_SALT", "test_salt_16_chars");
    }

    // The shape the web app stores (encryptConfig): the whole config encrypted.
    let plaintext = json!({
        "apiKey": "sk-test",
        "apiUrl": null,
        "dimensions": null,
        "maxModelLen": null,
        "model": "text-embedding-3-small"
    });
    let encrypted = EncryptionService::new()
        .unwrap()
        .encrypt_json(&plaintext)
        .unwrap();
    let stored = json!({"encrypted_data": encrypted, "version": 1});

    // SQL's view of it, the bug this replaces: no plaintext model key.
    assert!(stored.get("model").is_none());
    assert_eq!(
        model_from_config(stored.clone()).unwrap().as_deref(),
        Some("text-embedding-3-small")
    );

    // Another key cannot decrypt it: an error, never a wrong model.
    unsafe {
        std::env::set_var(
            "ENCRYPTION_KEY",
            "another_master_key_that_is_long_enough_32",
        );
    }
    assert!(model_from_config(stored).is_err());
}
