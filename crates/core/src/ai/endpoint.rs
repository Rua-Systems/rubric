//! Which completion endpoints may be used.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use anyhow::{Result, bail};
use reqwest::Url;

/// Checks an endpoint URL. HTTPS works anywhere. Plain HTTP only reaches
/// this machine or a private network, written as `localhost` or as an IP
/// address: a host name could resolve to a public address.
pub fn check(endpoint: &str) -> Result<Url> {
	let url = Url::parse(endpoint.trim())
		.map_err(|err| anyhow::anyhow!("ai.endpoint is not a valid URL: {err}"))?;
	if !url.username().is_empty() || url.password().is_some() {
		bail!(
			"ai.endpoint must not contain a user name or password; put the key in the environment variable named by ai.api_key_env"
		);
	}
	match url.scheme() {
		"https" => {}
		"http" => {
			let local = match url.host() {
				Some(url::Host::Domain(domain)) => {
					let domain = domain.to_ascii_lowercase();
					domain == "localhost" || domain.ends_with(".localhost")
				}
				Some(url::Host::Ipv4(ip)) => is_private(IpAddr::V4(ip)),
				Some(url::Host::Ipv6(ip)) => is_private(IpAddr::V6(ip)),
				None => false,
			};
			if !local {
				bail!(
					"ai.endpoint uses plain HTTP for a public host; use https, or http only for localhost or a private network address"
				);
			}
		}
		other => bail!("ai.endpoint must be an http or https URL, not {other}"),
	}
	Ok(url)
}

/// Loopback, private (RFC 1918, unique local) or link-local.
pub fn is_private(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(ip) => is_private_v4(ip),
		IpAddr::V6(ip) => {
			if let Some(v4) = ip.to_ipv4_mapped() {
				return is_private_v4(v4);
			}
			let first = ip.segments()[0];
			ip == Ipv6Addr::LOCALHOST || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
		}
	}
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
	ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

/// The URL without its query, for messages: a query could hold a secret.
pub fn display(url: &Url) -> String {
	let mut shown = url.clone();
	shown.set_query(None);
	shown.set_fragment(None);
	shown.to_string()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn https_is_allowed_everywhere() {
		assert!(check("https://api.example.com/v1/completions").is_ok());
		assert!(check("https://8.8.8.8/v1").is_ok());
	}

	#[test]
	fn plain_http_only_for_local_and_private_addresses() {
		for allowed in [
			"http://localhost:11434/api/generate",
			"http://LOCALHOST/x",
			"http://model.localhost/x",
			"http://127.0.0.1:8080/completion",
			"http://10.1.2.3/v1",
			"http://172.16.0.5/v1",
			"http://172.31.255.255/v1",
			"http://192.168.1.20:5000/v1",
			"http://169.254.10.10/v1",
			"http://[::1]:8000/v1",
			"http://[fd12:3456::1]/v1",
			"http://[fe80::1]/v1",
		] {
			assert!(check(allowed).is_ok(), "{allowed}");
		}
		for refused in [
			"http://api.example.com/v1",
			"http://8.8.8.8/v1",
			"http://172.32.0.1/v1",
			"http://192.169.0.1/v1",
			"http://[2001:db8::1]/v1",
			"http://localhost.example.com/v1",
			"ftp://localhost/x",
			"localhost:8080",
		] {
			assert!(check(refused).is_err(), "{refused}");
		}
	}

	#[test]
	fn credentials_in_the_url_are_refused() {
		assert!(check("https://user:secret@example.com/v1").is_err());
	}

	#[test]
	fn messages_leave_out_the_query() {
		let url = check("https://example.com/v1/x?key=secret").unwrap();
		assert_eq!(display(&url), "https://example.com/v1/x");
	}
}
