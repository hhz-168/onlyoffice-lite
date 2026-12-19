use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde_json::Value;

use crate::util::now_secs;

/// Verify an HS256 JWT issued by the integrator (editor config token or session token).
/// Expiration is validated manually with a small leeway when the `exp` claim exists.
pub fn decode_token(secret: &str, token: &str) -> Result<Value, String> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    validation.validate_aud = false;
    validation.algorithms = vec![Algorithm::HS256];
    let data = decode::<Value>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|e| format!("jwt decode failed: {e}"))?;
    let claims = data.claims;
    if let Some(exp) = claims.get("exp").and_then(|v| v.as_i64()) {
        if exp + 30 < now_secs() {
            return Err("jwt expired".to_string());
        }
    }
    if !claims.is_object() {
        return Err("jwt payload is not an object".to_string());
    }
    Ok(claims)
}

/// Verify a token against several accepted secrets and return the matching secret so
/// subsequent callbacks/session tokens are signed with the integrator's own key.
pub fn decode_token_any(secrets: &[String], token: &str) -> Result<(Value, String), String> {
    let mut last_err = String::from("no JWT secret configured");
    for secret in secrets {
        match decode_token(secret, token) {
            Ok(claims) => return Ok((claims, secret.clone())),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

pub fn sign_token(secret: &str, claims: &Value) -> Result<String, String> {
    encode(
        &Header::new(Algorithm::HS256),
        claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|e| format!("jwt sign failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_and_expiry() {
        let claims = json!({"document": {"key": "abc"}, "editorConfig": {"mode": "edit"}});
        let token = sign_token("s3cret", &claims).unwrap();
        let decoded = decode_token("s3cret", &token).unwrap();
        assert_eq!(decoded["document"]["key"], "abc");
        assert!(decode_token("other", &token).is_err());

        let expired = json!({"document": {"key": "abc"}, "exp": 1});
        let token = sign_token("s3cret", &expired).unwrap();
        assert!(decode_token("s3cret", &token).is_err());
    }

    #[test]
    fn decodes_with_any_configured_secret() {
        let token = sign_token("second", &json!({"document": {"key": "k"}})).unwrap();
        let secrets = vec!["first".to_string(), "second".to_string()];
        let (claims, matched) = decode_token_any(&secrets, &token).unwrap();
        assert_eq!(claims["document"]["key"], "k");
        assert_eq!(matched, "second");
        assert!(decode_token_any(&["first".to_string()], &token).is_err());
    }
}
