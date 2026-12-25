//! Confere a assinatura `sha256=<hex>` (`X-Hub-Signature` no Bitbucket, `X-Hub-Signature-256` no
//! GitHub).

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// `true` só se o cabeçalho traz o HMAC-SHA256 do corpo com o segredo.
/// A comparação é em tempo constante (`verify_slice`).
pub fn verify(secret: &[u8], body: &[u8], header: Option<&str>) -> bool {
    let Some(hex) = header.and_then(|h| h.strip_prefix("sha256=")) else {
        return false;
    };
    let Some(sig) = decode_hex(hex) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &[u8], body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(body);
        let hex: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sha256={hex}")
    }

    #[test]
    fn aceita_assinatura_valida() {
        let h = sign(b"segredo", b"{\"a\":1}");
        assert!(verify(b"segredo", b"{\"a\":1}", Some(&h)));
    }

    #[test]
    fn recusa_corpo_alterado() {
        let h = sign(b"segredo", b"{\"a\":1}");
        assert!(!verify(b"segredo", b"{\"a\":2}", Some(&h)));
    }

    #[test]
    fn recusa_cabecalho_ausente() {
        assert!(!verify(b"segredo", b"x", None));
    }

    #[test]
    fn recusa_prefixo_errado() {
        let h = sign(b"segredo", b"x").replace("sha256=", "sha1=");
        assert!(!verify(b"segredo", b"x", Some(&h)));
    }

    #[test]
    fn recusa_hex_invalido() {
        assert!(!verify(b"segredo", b"x", Some("sha256=zz")));
        assert!(!verify(b"segredo", b"x", Some("sha256=abc")));
        assert!(!verify(b"segredo", b"x", Some("sha256=")));
    }
}
