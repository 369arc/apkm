//! Signing-certificate policy: installed certificate, catalog pin and state
//! pin checks. Full cryptographic signature verification is done by Android
//! at install time; apkm pins and compares the signer certificate identity.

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

/// Stale state pin detected when the installed certificate already matches the
/// catalog pin (for example after the app was manually reinstalled with a new
/// signer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleStatePin {
    pub old: String,
    pub new: String,
}

/// Result of the signature policy check, including an optional stale state pin
/// that should be updated in `state.json` after a successful install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyCheck {
    pub verdict: SigVerdict,
    pub stale_state_pin: Option<StaleStatePin>,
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

/// Detect a stale state pin: catalog and state pins differ, but the installed
/// certificate already matches the catalog pin (so the app was reinstalled
/// under the catalog's signer).
pub fn stale_state_pin(
    installed_cert: Option<&str>,
    catalog_pin: Option<&str>,
    state_pin: Option<&str>,
) -> Option<StaleStatePin> {
    let cat = catalog_pin.and_then(normalize_pin)?;
    let stp = state_pin.and_then(normalize_pin)?;
    if cat == stp {
        return None;
    }
    let inst = installed_cert.and_then(normalize_pin)?;
    if inst == cat {
        Some(StaleStatePin { old: stp, new: cat })
    } else {
        None
    }
}

/// Apply the APK signature policy and report a stale state pin that can be
/// safely reconciled.
///
/// - catalog pin == state pin (or only one is present): previous rules
/// - catalog pin != state pin, installed cert == catalog pin: the state pin is
///   stale; do not block, return it in [`PolicyCheck::stale_state_pin`] and
///   continue as if there were no state pin (new cert must match installed and
///   catalog pin)
/// - catalog pin != state pin otherwise: `SIGNATURE_MISMATCH` if the installed
///   cert differs from the new cert, else `PIN_CONFLICT`
/// - installed cert differs from the new cert -> `SIGNATURE_MISMATCH`
/// - effective pin differs from the new cert -> `CERT_PIN_MISMATCH`
/// - no pin at all (fresh install, catalog without cert) -> `NewPin` (TOFU)
pub fn check_signature_policy_reconciled(
    installed_cert: Option<&str>,
    catalog_pin: Option<&str>,
    state_pin: Option<&str>,
    new_cert: &str,
) -> Result<PolicyCheck, String> {
    let cat = catalog_pin.and_then(normalize_pin);
    let stp = state_pin.and_then(normalize_pin);
    let inst = installed_cert.and_then(normalize_pin);
    let new = new_cert.trim().to_ascii_lowercase();
    let stale = stale_state_pin(installed_cert, catalog_pin, state_pin);

    if let Some(stale_pin) = stale {
        // Installed already matches the catalog pin; drop the stale state pin.
        // Check the catalog pin before installed so a release with the old
        // signer reports CERT_PIN_MISMATCH (not a misleading SIGNATURE_MISMATCH).
        let c = cat.as_ref().expect("stale state pin implies catalog pin");
        if *c != new {
            return Err(format!(
                "CERT_PIN_MISMATCH: pinned certificate {} differs from release certificate {}",
                c, new
            ));
        }
        return Ok(PolicyCheck {
            verdict: SigVerdict::MatchesInstalledAndPin,
            stale_state_pin: Some(stale_pin),
        });
    }

    if let (Some(c), Some(s)) = (&cat, &stp) {
        if c != s {
            if let Some(inst) = &inst {
                if *inst != new {
                    return Err(format!(
                        "SIGNATURE_MISMATCH: installed certificate {} differs from release certificate {}; \
                         updating is not possible without reinstalling the app manually (apkm will not uninstall it)",
                        inst, new
                    ));
                }
            }
            return Err(format!(
                "PIN_CONFLICT: catalog cert_sha256 {} differs from state pin {} \
                 (fix the catalog entry or remove the state pin)",
                c, s
            ));
        }
    }
    if let Some(inst) = &inst {
        if *inst != new {
            return Err(format!(
                "SIGNATURE_MISMATCH: installed certificate {} differs from release certificate {}; \
                 updating is not possible without reinstalling the app manually (apkm will not uninstall it)",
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
    Ok(PolicyCheck {
        verdict,
        stale_state_pin: None,
    })
}

/// Apply the APK signature policy (verdict only; see
/// [`check_signature_policy_reconciled`] for the stale-state-pin warning).
pub fn check_signature_policy(
    installed_cert: Option<&str>,
    catalog_pin: Option<&str>,
    state_pin: Option<&str>,
    new_cert: &str,
) -> Result<SigVerdict, String> {
    Ok(
        check_signature_policy_reconciled(installed_cert, catalog_pin, state_pin, new_cert)?
            .verdict,
    )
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
    fn stale_state_pin_reconciliation() {
        // (1) cat=B, state=A, installed=B, new=B -> reconcile, no block.
        let ok = check_signature_policy_reconciled(Some(B), Some(B), Some(A), B).unwrap();
        assert_eq!(ok.verdict, SigVerdict::MatchesInstalledAndPin);
        let stale = ok.stale_state_pin.unwrap();
        assert_eq!(stale.old, A);
        assert_eq!(stale.new, B);
        assert_eq!(
            check_signature_policy(Some(B), Some(B), Some(A), B).unwrap(),
            SigVerdict::MatchesInstalledAndPin
        );
        // (2) cat=B, state=A, installed=None, new=B -> PIN_CONFLICT.
        let err = check_signature_policy_reconciled(None, Some(B), Some(A), B).unwrap_err();
        assert!(err.starts_with("PIN_CONFLICT"), "{err}");
        // (3) cat=B, state=A, installed=A, new=B -> SIGNATURE_MISMATCH.
        let err = check_signature_policy_reconciled(Some(A), Some(B), Some(A), B).unwrap_err();
        assert!(err.starts_with("SIGNATURE_MISMATCH"), "{err}");
        // (4) cat=B, state=A, installed=B, new=A -> CERT_PIN_MISMATCH.
        let err = check_signature_policy_reconciled(Some(B), Some(B), Some(A), A).unwrap_err();
        assert!(err.starts_with("CERT_PIN_MISMATCH"), "{err}");
        // (5) cat=None, state=A, installed=B, new=B -> state is the only pin.
        let err = check_signature_policy_reconciled(Some(B), None, Some(A), B).unwrap_err();
        assert!(err.starts_with("CERT_PIN_MISMATCH"), "{err}");
        // stale helper only fires when installed matches catalog.
        assert!(stale_state_pin(Some(B), Some(B), Some(A)).is_some());
        assert!(stale_state_pin(None, Some(B), Some(A)).is_none());
        assert!(stale_state_pin(Some(A), Some(B), Some(A)).is_none());
        assert!(stale_state_pin(Some(B), Some(B), Some(B)).is_none());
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
