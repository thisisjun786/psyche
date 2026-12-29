// SPDX-License-Identifier: AGPL-3.0-only
use psyche_types::Unsure;
use std::net::{IpAddr, Ipv4Addr};
use tokio_postgres::{Config, config::Host};

fn invalid() -> Unsure {
    Unsure("expected a single local PostgreSQL endpoint".into())
}

/// Parse a local seat connection and return sensitive strings for redaction.
/// Neither the input nor either part of the result should be logged.
pub fn local_config(value: &str) -> Result<(Config, Vec<String>), Unsure> {
    let mut config: Config = value.parse().map_err(|_| invalid())?;
    // A supplied hostaddr takes precedence even over a Unix socket.
    if !config.get_hostaddrs().is_empty()
        || config.get_ports().len() > 1
        || config.get_ports().contains(&0)
        || value.contains('\0')
    {
        return Err(invalid());
    }
    match config.get_hosts() {
        #[cfg(unix)]
        [Host::Unix(path)]
            if path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0) => {}
        [Host::Tcp(host)] if host.eq_ignore_ascii_case("localhost") => {
            config.hostaddr(Ipv4Addr::LOCALHOST.into());
        }
        [Host::Tcp(host)] if host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) => {}
        _ => return Err(invalid()),
    }

    // The role alone can be the fixed CLI identity ("psyche" or "local").
    // Protect the whole setting and passwords, including short passwords.
    let mut secrets = vec![value.to_owned()];
    if let Some(password) = config.get_password() {
        let password = std::str::from_utf8(password).map_err(|_| invalid())?;
        if !password.is_empty() {
            secrets.push(password.to_owned());
        }
    }
    if let Some(url) = value
        .strip_prefix("postgres://")
        .or_else(|| value.strip_prefix("postgresql://"))
    {
        let rest = if let Some((credentials, rest)) = url.split_once('@') {
            if let Some((_, password)) = credentials.split_once(':') {
                let auth = format!("postgres://{credentials}@");
                collect(&mut secrets, &auth, password)?;
            }
            rest
        } else {
            url
        };
        if let Some((_, query)) = rest.split_once('?') {
            for pair in query.split('&').filter(|pair| !pair.is_empty()) {
                let (_, raw) = pair.split_once('=').ok_or_else(invalid)?;
                // The driver also decodes percent escapes in parameter names.
                collect(&mut secrets, &format!("postgres://?{pair}"), raw)?;
            }
        }
    } else {
        keyword_secrets(value, &mut secrets)?;
    }
    Ok((config, secrets))
}

// Parse credentials individually so a later override cannot hide an earlier
// secret. Let the driver handle both URL decoding and keyword unescaping.
fn collect(secrets: &mut Vec<String>, fragment: &str, raw: &str) -> Result<(), Unsure> {
    let part: Config = fragment.parse().map_err(|_| invalid())?;
    let Some(bytes) = part.get_password() else {
        return Ok(());
    };
    for text in [raw, std::str::from_utf8(bytes).map_err(|_| invalid())?] {
        if text.contains('\0') {
            return Err(invalid());
        }
        if !text.is_empty() && !secrets.iter().any(|s| s == text) {
            secrets.push(text.to_owned());
        }
    }
    Ok(())
}

// Config exposes decoded values only. Walk the already parsed keyword input
// to retain the original spellings, including backslash-escaped whitespace.
fn keyword_secrets(mut input: &str, secrets: &mut Vec<String>) -> Result<(), Unsure> {
    while !input.trim_start().is_empty() {
        input = input.trim_start();
        let (key, tail) = input.split_once('=').ok_or_else(invalid)?;
        let tail = tail.trim_start();
        let quoted = tail.starts_with('\'');
        let body = tail.strip_prefix('\'').unwrap_or(tail);
        let mut chars = body.char_indices();
        let mut end = body.len();
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                chars.next().ok_or_else(invalid)?;
            } else if (quoted && c == '\'') || (!quoted && c.is_whitespace()) {
                end = i;
                break;
            }
        }
        let rest = body.get(end + usize::from(quoted)..).ok_or_else(invalid)?;
        if key.trim_end() == "password" {
            collect(secrets, &input[..input.len() - rest.len()], &body[..end])?;
        }
        input = rest;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_names_do_not_hide_the_cli_owner() {
        for role in ["psyche", "local", "core"] {
            let input = format!("user={role} host={}", "localhost");
            let (_, secrets) = local_config(&input).unwrap();
            assert!(secrets == [input]);
        }
    }

    #[test]
    fn accepts_loopback_and_pins_localhost() {
        for host in ["127.0.0.2", "::1", "localhost"] {
            let (config, _) = local_config(&format!("host={host}")).unwrap();
            if host == "localhost" {
                assert_eq!(config.get_hostaddrs(), &[IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            } else {
                assert!(config.get_hostaddrs().is_empty());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn accepts_absolute_socket() {
        let dir = "/tmp";
        let (config, _) = local_config(&format!("host={dir}")).unwrap();
        assert!(matches!(config.get_hosts(), [Host::Unix(path)] if path.is_absolute()));
    }

    #[test]
    fn rejects_invalid_or_ambiguous_endpoints_without_echoing_input() {
        let local = "127.0.0.1";
        for input in [
            String::new(),
            " \t".into(),
            "invalid".into(),
            format!("port={}", 5432),
            format!("hostaddr={local}"),
            format!("host={local} hostaddr={}", "192.0.2.1"),
            format!("host={} hostaddr={local}", "/tmp"),
            format!("host={local},{local}"),
            format!("host={local} host={local}"),
            format!("host={local} port={},{}", 1, 2),
            format!("host={local} port={}", 0),
            format!("host={}", "''"),
            format!("host={}", "relative/path"),
            format!("host={}", "localhost.example"),
            format!("host={}", "192.0.2.1"),
            format!("host={}", "::"),
        ] {
            let Err(err) = local_config(&input) else {
                panic!("accepted invalid input");
            };
            assert!(err.0 == invalid().0);
        }
    }

    #[test]
    fn retains_raw_and_decoded_credentials_even_after_override() {
        let short = char::from(120).to_string();
        let encoded = format!("%{:02X}", short.as_bytes()[0]);
        let other = format!("{short}{short}");
        let scheme = "postgresql";
        let url = format!("{scheme}://{encoded}:{other}@[::1]/?pass%77ord={encoded}");
        let (config, secrets) = local_config(&url).unwrap();
        assert!(config.get_password() == Some(short.as_bytes()));
        for text in [&url, &short, &encoded, &other] {
            assert!(secrets.contains(text));
        }

        let raw = format!("{short}\\ {short}");
        let decoded = format!("{short} {short}");
        let input = format!("host={} user='' password = '{raw}'", "localhost");
        let (_, secrets) = local_config(&input).unwrap();
        assert!(secrets.contains(&raw) && secrets.contains(&decoded));
        assert!(secrets.iter().all(|text| !text.is_empty()));
    }
}
