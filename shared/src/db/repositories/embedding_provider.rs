use crate::db::error::DatabaseError;
use crate::encryption::{EncryptedData, EncryptionService};
use serde_json::Value as JsonValue;
use sqlx::PgPool;

#[derive(Clone)]
pub struct EmbeddingProviderRepository {
    pool: PgPool,
}

impl EmbeddingProviderRepository {
    pub fn new(pool: &PgPool) -> Self {
        Self { pool: pool.clone() }
    }

    pub async fn has_active_provider(&self) -> Result<bool, DatabaseError> {
        let row: (bool,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM embedding_providers WHERE is_current = TRUE AND is_deleted = FALSE)",
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(row.0)
    }

    /// The `model` of the current provider's config, or None when there is no
    /// current provider or its config names none. The web app stores the whole
    /// config encrypted, so SQL's `config->>'model'` is NULL; this decrypts it
    /// and needs ENCRYPTION_KEY and ENCRYPTION_SALT.
    pub async fn current_model(&self) -> anyhow::Result<Option<String>> {
        let config: Option<JsonValue> = sqlx::query_scalar(
            "SELECT config FROM embedding_providers WHERE is_current = TRUE AND is_deleted = FALSE LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;

        match config {
            Some(config) => model_from_config(config),
            None => Ok(None),
        }
    }
}

/// The `model` of a provider config as stored: `{"encrypted_data": {...},
/// "version": 1}` (web/src/lib/server/crypto/encryption.ts `encryptConfig`) is
/// decrypted first; a plaintext config is read as is, as the web app and the AI
/// service also accept it.
pub fn model_from_config(config: JsonValue) -> anyhow::Result<Option<String>> {
    let config = match config.get("encrypted_data") {
        Some(encrypted) if encrypted.is_object() => {
            let encrypted: EncryptedData = serde_json::from_value(encrypted.clone())?;
            EncryptionService::new()?.decrypt_json::<JsonValue>(&encrypted)?
        }
        _ => config,
    };

    Ok(config
        .get("model")
        .and_then(JsonValue::as_str)
        .filter(|model| !model.is_empty())
        .map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::model_from_config;
    use serde_json::json;

    // The encrypted case sets ENCRYPTION_KEY, so it runs in its own test binary:
    // shared/tests/embedding_provider_model_test.rs.

    #[test]
    fn plaintext_config_names_its_model() {
        let config = json!({"model": "text-embedding-3-small", "apiKey": "k"});
        assert_eq!(
            model_from_config(config).unwrap().as_deref(),
            Some("text-embedding-3-small")
        );
    }

    #[test]
    fn config_without_a_model_names_none() {
        assert_eq!(model_from_config(json!({"apiKey": "k"})).unwrap(), None);
        assert_eq!(model_from_config(json!({"model": ""})).unwrap(), None);
        assert_eq!(model_from_config(json!({"model": null})).unwrap(), None);
        assert_eq!(model_from_config(json!({})).unwrap(), None);
        assert_eq!(model_from_config(json!(null)).unwrap(), None);
    }
}
