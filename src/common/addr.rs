use hbb_common::anyhow::Context;
use hbb_common::{log, ResultType};
use std::net::{Ipv4Addr, SocketAddr};

fn parse_server_port(port: &str) -> ResultType<u16> {
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        hbb_common::anyhow::bail!("invalid port");
    }
    let port: u16 = port.parse().context("invalid port")?;
    // Leading zeros are fine ("080" is port 80); a zero port is not.
    hbb_common::anyhow::ensure!(port != 0, "invalid port");
    Ok(port)
}

fn is_valid_hostname(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let mut last_label = "";
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric()
            || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
        last_label = label;
    }
    !last_label.bytes().all(|b| b.is_ascii_digit())
}

fn validate_server_addr(host: &str) -> ResultType<()> {
    if host.is_empty() {
        hbb_common::anyhow::bail!("empty server address");
    }
    if let Some(rest) = host.strip_prefix('[') {
        let (_, port) = rest
            .split_once("]:")
            .context("invalid bracketed IPv6 address")?;
        parse_server_port(port)?;
        // Parse the complete endpoint: SocketAddr accepts a numeric scope id
        // ("[fe80::1%3]:21117") that Ipv6Addr alone rejects.
        host.parse::<SocketAddr>().context("invalid IPv6 address")?;
        return Ok(());
    }
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok(());
    }
    let host = match host.split_once(':') {
        Some((h, port)) => {
            parse_server_port(port)?;
            h
        }
        None => host,
    };
    if host.parse::<Ipv4Addr>().is_ok() || is_valid_hostname(host) {
        Ok(())
    } else {
        hbb_common::anyhow::bail!("invalid host");
    }
}

pub(crate) fn test_if_valid_server(host: &str, name: &str) -> ResultType<()> {
    let res = validate_server_addr(host);
    if let Err(err) = &res {
        log::error!("Invalid {} {}: {}", name, host, err);
    }
    res
}

pub(crate) fn get_servers(s: &str, tag: &str) -> Vec<String> {
    let servers: Vec<String> = s
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty() && test_if_valid_server(x, tag).is_ok())
        .map(|x| x.to_owned())
        .collect();
    log::info!("{}={:?}", tag, servers);
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_server_addresses_without_dns() {
        for valid in [
            "relay.example.invalid:21117",
            "relay.example.invalid",
            "relay-1.sub.example.invalid.",
            "relay.xn--p1ai:21117",
            "localhost",
            "localhost:21117",
            "hbbr:21117",
            "127.0.0.1",
            "127.0.0.1:21117",
            "192.0.2.1",
            "192.0.2.1:21117",
            "192.0.2.1:080",
            "relay.example.com:080",
            "2001:db8::1",
            "::1",
            "[2001:db8::1]:21117",
            "[2001:db8::1]:080",
            "[fe80::1%3]:21117",
        ] {
            assert!(
                test_if_valid_server(valid, "relay-servers").is_ok(),
                "expected valid server address: {valid}"
            );
        }

        let max_label = "a".repeat(63);
        let over_label = "a".repeat(64);
        let max_host = format!("{max_label}.{max_label}.{max_label}.{}", "a".repeat(61));
        let over_host = format!("{max_label}.{max_label}.{max_label}.{}", "a".repeat(62));
        assert_eq!(max_host.len(), 253);
        assert_eq!(over_host.len(), 254);
        assert!(test_if_valid_server(&max_host, "relay-servers").is_ok());
        assert!(test_if_valid_server(&over_host, "relay-servers").is_err());
        assert!(test_if_valid_server(&format!("{over_label}.example"), "relay-servers").is_err());

        for invalid in [
            "",
            "   ",
            ":21117",
            "relay.example.com:",
            "relay.example.com:0",
            "relay.example.com:000",
            "relay.example.com:65536",
            "relay.example.com:abc",
            "relay.example.com:+21117",
            "relay.example.com:21117:extra",
            "192.0.2.1:0",
            "192.0.2.1:99999",
            "256.0.0.1",
            "256.0.0.1:21117",
            "[2001:db8::1]",
            "[2001:db8::1]:0",
            "[2001:db8::1]:000",
            "[2001:db8::1]:+80",
            "[2001:db8::1]:abc",
            "[fe80::1%eth0]:21117",
            "[not-an-ip]:21117",
            "[::1",
            "http://relay.example.com:21117",
            "relay.example.com/path",
            "relay example.com:21117",
            "-relay.example.com",
            "relay-.example.com",
            "relay..example.com",
            ".relay.example.com",
            ".",
            "12345",
        ] {
            assert!(
                test_if_valid_server(invalid, "relay-servers").is_err(),
                "expected invalid server address: {invalid}"
            );
        }

        assert_eq!(
            get_servers(
                "relay.example.invalid:21117, 192.0.2.1:080, [fe80::1%3]:21117, bad:0, ",
                "relay-servers"
            ),
            vec![
                "relay.example.invalid:21117",
                "192.0.2.1:080",
                "[fe80::1%3]:21117",
            ]
        );
    }

    #[test]
    fn keeps_domain_entries_of_issue_757() {
        // #757: a domain relay server has to survive parsing even when it does
        // not resolve at startup. Validation used to go through ToSocketAddrs,
        // which dropped every domain and left relay-servers=[] behind.
        assert_eq!(
            get_servers("foo.bar.tld:21117", "relay-servers"),
            vec!["foo.bar.tld:21117"]
        );
        assert_eq!(
            get_servers("1.2.3.4:21117,[2001:db8::1]:21117", "relay-servers"),
            vec!["1.2.3.4:21117", "[2001:db8::1]:21117"]
        );
        for invalid in [
            "",
            "   ",
            ":21117",
            "foo.bar.tld:",
            "foo.bar.tld:0",
            "foo.bar.tld:abc",
            "foo.bar.tld:21117:9",
            "foo bar.tld:21117",
            "foo\tbar.tld:21117",
            "foo\u{0}bar.tld:21117",
        ] {
            assert!(
                get_servers(invalid, "relay-servers").is_empty(),
                "expected invalid server address: {invalid:?}"
            );
        }
    }
}
