//! Signing-certificate policy: installed certificate, catalog pin and state
//! pin checks. Full cryptographic signature verification is done by Android
//! at install time; apkpm pins and compares the signer certificate identity.

/// Normalize a certificate pin / fingerprint: trim whitespace and lowercase hex.
/// Returns `None` for empty strings.
pub fn normalize_pin(s: &str) -> Option<String> {
    let t = s.trim().to_ascii_lowercase();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigVerdict {
    MatchesInstalled,
    MatchesCatalogPin,
    MatchesStatePin,
    MatchesInstalledAndPin,
    NewPin,
}

impl SigVerdict {
    pub fn message(&self) -> &'static str {
        match self {
            SigVerdict::MatchesInstalled => "signature cert matches installed",
            SigVerdict::MatchesCatalogPin => "signature cert matches catalog pin",
            SigVerdict::MatchesStatePin => "signature cert matches state pin",
            SigVerdict::MatchesInstalledAndPin => "signature cert matches installed and pin",
            SigVerdict::NewPin => "signature cert pinned on first install (TOFU)",
        }
    }
}

/// Apply the APK signature policy.
///
/// - catalog pin and state pin both present but different -> `PIN_CONFLICT`
/// - installed cert differs from the new cert -> `SIGNATURE_MISMATCH`
///   (never uninstall/replace automatically)
/// - effective pin differs from the new cert -> `CERT_PIN_MISMATCH`
/// - no pin at all (fresh install, catalog without cert) -> `NewPin` (TOFU)
pub fn check_signature_policy(
    installed_cert: Option<&str>,
    catalog_pin: Option<&str>,
    state_pin: Option<&str>,
    new_cert: &str,
) -> Result<SigVerdict, String> {
    let cat = catalog_pin.and_then(normalize_pin);
    let stp = state_pin.and_then(normalize_pin);
    let new = new_cert.trim().to_ascii_lowercase();

    if let (Some(c), Some(s)) = (&cat, &stp) {
        if c != s {
            return Err(format!(
                "PIN_CONFLICT: catalog cert_sha256 {} differs from state pin {} \
                 (fix the catalog entry or remove the state pin)",
                c, s
            ));
        }
    }
    if let Some(inst) = installed_cert {
        let inst = normalize_pin(inst).unwrap_or_default();
        if inst != new {
            return Err(format!(
                "SIGNATURE_MISMATCH: installed certificate {} differs from release certificate {}; \
                 updating is not possible without reinstalling the app manually (apkpm will not uninstall it)",
                inst, new
            ));
        }
    }
    let pin = cat.as_ref().or(stp.as_ref());
    if let Some(p) = pin {
        if *p != new {
            return Err(format!(
                "CERT_PIN_MISMATCH: pinned certificate {} differs from release certificate {}",
                p, new
            ));
        }
    }
    let verdict = match (installed_cert.is_some(), cat.is_some(), stp.is_some()) {
        (true, true, _) | (true, false, true) => SigVerdict::MatchesInstalledAndPin,
        (true, false, false) => SigVerdict::MatchesInstalled,
        (false, true, _) => SigVerdict::MatchesCatalogPin,
        (false, false, true) => SigVerdict::MatchesStatePin,
        (false, false, false) => SigVerdict::NewPin,
    };
    Ok(verdict)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn normalize_pin_trims_and_lowercases() {
        assert_eq!(normalize_pin("  ABCDef  "), Some("abcdef".to_string()));
        assert_eq!(normalize_pin(""), None);
        assert_eq!(normalize_pin("   "), None);
    }

    #[test]
    fn fresh_install_tofu() {
        assert_eq!(
            check_signature_policy(None, None, None, A).unwrap(),
            SigVerdict::NewPin
        );
    }

    #[test]
    fn matches_installed_only() {
        assert_eq!(
            check_signature_policy(Some(A), None, None, A).unwrap(),
            SigVerdict::MatchesInstalled
        );
        assert_eq!(
            check_signature_policy(Some(A), Some(A), None, A).unwrap(),
            SigVerdict::MatchesInstalledAndPin
        );
        assert_eq!(
            check_signature_policy(Some(A), None, Some(A), A).unwrap(),
            SigVerdict::MatchesInstalledAndPin
        );
    }

    #[test]
    fn catalog_and_state_pins() {
        assert_eq!(
            check_signature_policy(None, Some(A), None, A).unwrap(),
            SigVerdict::MatchesCatalogPin
        );
        assert_eq!(
            check_signature_policy(None, None, Some(A), A).unwrap(),
            SigVerdict::MatchesStatePin
        );
    }

    #[test]
    fn signature_mismatch_with_installed() {
        let err = check_signature_policy(Some(B), None, None, A).unwrap_err();
        assert!(err.starts_with("SIGNATURE_MISMATCH"), "{err}");
        assert!(err.contains("will not uninstall"));
        // Even if a pin matches the new cert, installed mismatch wins.
        let err = check_signature_policy(Some(B), Some(A), None, A).unwrap_err();
        assert!(err.starts_with("SIGNATURE_MISMATCH"), "{err}");
    }

    #[test]
    fn cert_pin_mismatch() {
        let err = check_signature_policy(None, Some(B), None, A).unwrap_err();
        assert!(err.starts_with("CERT_PIN_MISMATCH"), "{err}");
        let err = check_signature_policy(None, None, Some(B), A).unwrap_err();
        assert!(err.starts_with("CERT_PIN_MISMATCH"), "{err}");
        let err = check_signature_policy(Some(A), Some(B), Some(A), A).unwrap_err();
        assert!(err.starts_with("PIN_CONFLICT"), "{err}");
    }

    #[test]
    fn pin_conflict_detected() {
        let err = check_signature_policy(None, Some(A), Some(B), A).unwrap_err();
        assert!(err.starts_with("PIN_CONFLICT"), "{err}");
        let err = check_signature_policy(None, Some(A), Some(B), B).unwrap_err();
        assert!(err.starts_with("PIN_CONFLICT"), "{err}");
    }

    #[test]
    fn case_insensitive_hex() {
        let upper = A.to_ascii_uppercase();
        assert_eq!(
            check_signature_policy(Some(&upper), None, None, A).unwrap(),
            SigVerdict::MatchesInstalled
        );
    }

    #[test]
    fn verdict_messages() {
        assert!(SigVerdict::MatchesInstalled
            .message()
            .contains("matches installed"));
        assert!(SigVerdict::MatchesCatalogPin
            .message()
            .contains("catalog pin"));
        assert!(SigVerdict::NewPin.message().contains("TOFU"));
    }
}
