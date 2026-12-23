//! Security descriptors for the service's named pipe (pure).

/// True for a well-formed string SID such as `S-1-5-21-1004336348-1177238915-682003330-512`.
pub fn is_valid_sid(sid: &str) -> bool {
    let mut parts = sid.split('-');
    if parts.next() != Some("S") || parts.next() != Some("1") {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    // Identifier authority plus at least one sub-authority, at most 15 sub-authorities.
    (2..=16).contains(&rest.len())
        && rest
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// SDDL for `\\.\pipe\opendesk-service`:
/// - deny all access to network logons (`NU`), on top of `PIPE_REJECT_REMOTE_CLIENTS`;
/// - full control for SYSTEM (`SY`), the service itself;
/// - read and write for the interactive console user, if one is signed in.
///
/// Nobody else can connect, and only SYSTEM can create further pipe instances.
///
/// # Errors
///
/// If `user_sid` is not a valid SID string (it is inserted into the SDDL, so it is checked).
pub fn pipe_sddl(user_sid: Option<&str>) -> Result<String, String> {
    let mut sddl = String::from("D:P(D;;GA;;;NU)(A;;GA;;;SY)");
    if let Some(sid) = user_sid {
        if !is_valid_sid(sid) {
            return Err(format!("not a valid SID: {sid:?}"));
        }
        sddl.push_str(&format!("(A;;GRGW;;;{sid})"));
    }
    Ok(sddl)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

    #[test]
    fn sid_validation() {
        assert!(is_valid_sid(USER));
        assert!(is_valid_sid("S-1-5-18"));
        for bad in [
            "",
            "S-1",
            "S-1-5",
            "S-2-5-18",
            "s-1-5-18",
            "S-1-5-18)(A;;GA;;;WD",
            "S-1-5--18",
            "S-1-5-x",
        ] {
            assert!(!is_valid_sid(bad), "{bad:?}");
        }
    }

    #[test]
    fn system_only_without_a_user() {
        assert_eq!(pipe_sddl(None).unwrap(), "D:P(D;;GA;;;NU)(A;;GA;;;SY)");
    }

    #[test]
    fn adds_the_console_user() {
        assert_eq!(
            pipe_sddl(Some(USER)).unwrap(),
            format!("D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GRGW;;;{USER})")
        );
    }

    #[test]
    fn refuses_injection() {
        assert!(pipe_sddl(Some("S-1-5-18)(A;;GA;;;WD)")).is_err());
        assert!(pipe_sddl(Some("WD")).is_err());
    }
}
