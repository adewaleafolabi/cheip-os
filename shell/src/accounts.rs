//! Accounts on a server (CalDAV, CardDAV): their passwords and
//! the addresses of the providers people use most. The list itself is in
//! the store (`store::Account`), which never holds a password: that is in
//! the vault only, and nothing here prints it.

#[cfg(feature = "native")]
fn vault_key(id: &str) -> String {
    format!("account_pass:{id}")
}

/// An account's password (None: not there, or the vault is still locked)
#[cfg(feature = "native")]
pub fn pass(id: &str) -> Option<String> {
    crate::vault::get(&vault_key(id))
}

#[cfg(not(feature = "native"))]
pub fn pass(_id: &str) -> Option<String> {
    None
}

/// Keep an account's password, or forget it (None). False when the vault
/// is locked or could not be written: the password is then kept nowhere,
/// and an account just added must not be kept either
/// (`Store::remove_account`). A password left under the same id by an
/// account of before would otherwise go to the new one's server.
/// Forgetting works with the vault locked too
#[must_use = "an account without its password must not be kept"]
#[cfg(feature = "native")]
pub fn set_pass(id: &str, pass: Option<&str>) -> bool {
    match pass {
        Some(_) => crate::vault::set(&vault_key(id), pass),
        None => crate::vault::forget_one(&vault_key(id)),
    }
}

#[must_use = "an account without its password must not be kept"]
#[cfg(not(feature = "native"))]
pub fn set_pass(_id: &str, _pass: Option<&str>) -> bool {
    false
}

/// The server of a known provider, from the email address, and a hint for
/// the password field (in English: the caller translates it)
pub fn preset(email: &str) -> Option<(&'static str, &'static str)> {
    let (user, domain) = email.trim().rsplit_once('@')?;
    if user.is_empty() {
        return None;
    }
    let server = match domain.to_ascii_lowercase().as_str() {
        "fastmail.com" | "fastmail.fm" => "https://caldav.fastmail.com/",
        "icloud.com" | "me.com" | "mac.com" => "https://caldav.icloud.com/",
        _ => return None,
    };
    Some((server, "Use an app password"))
}

/// The server of an account's contacts. The providers have another host for
/// them than for calendars, on the same site. It goes by the server, not the
/// email: the password is that server's, and must not go to a provider the
/// account is not with
pub fn card_server(user: &str, server: &str) -> String {
    let server = if server.trim().is_empty() { preset(user).map_or("", |p| p.0) } else { server };
    let server = crate::calsync::server_url(server);
    let of = |site: &str| crate::dav::same_site(&server, site);
    if of("https://caldav.fastmail.com/") {
        "https://carddav.fastmail.com/".into()
    } else if of("https://caldav.icloud.com/") {
        "https://contacts.icloud.com/".into()
    } else {
        server
    }
}

/// Where the contacts of this account are: as kept, or by its server
pub fn card_url(a: &crate::store::Account) -> String {
    if a.card_server.trim().is_empty() { card_server(&a.user, &a.server) } else { crate::calsync::server_url(&a.card_server) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_for_contacts() {
        let own = "https://cloud.example.org/dav/";
        for (user, server, want) in [
            ("ada@icloud.com", "https://caldav.icloud.com/", "https://contacts.icloud.com/"),
            ("ada@fastmail.com", "https://caldav.fastmail.com/", "https://carddav.fastmail.com/"),
            // their own domain, the server written by hand
            ("ada@example.org", "caldav.fastmail.com", "https://carddav.fastmail.com/"),
            ("ada", own, own),
            // the password is the one of the server, whatever the user is called
            ("ada@icloud.com", own, own),
            ("ada@fastmail.com", "https://caldav.fastmail.com.example.org/", "https://caldav.fastmail.com.example.org/"),
            ("ada@icloud.com", "", "https://contacts.icloud.com/"),
        ] {
            let got = card_server(user, server);
            assert_eq!(got, want, "{user} {server}");
            assert!(server.is_empty() || crate::dav::same_site(&got, &crate::calsync::server_url(server)));
        }
    }

    #[test]
    fn presets_for_icloud_and_fastmail() {
        let server = |e: &str| preset(e).map(|p| p.0);
        for e in ["ada@icloud.com", "ada@me.com", "ada@mac.com", " Ada@iCloud.COM "] {
            assert_eq!(server(e), Some("https://caldav.icloud.com/"), "{e}");
        }
        for e in ["ada@fastmail.com", "ada@fastmail.fm"] {
            assert_eq!(server(e), Some("https://caldav.fastmail.com/"), "{e}");
        }
        assert_eq!(preset("ada@icloud.com").unwrap().1, "Use an app password");
        for e in ["ada@example.org", "icloud.com", "ada@noticloud.com", "ada@icloud.com.example.org", "@icloud.com", ""] {
            assert_eq!(preset(e), None, "{e}");
        }
    }
}
