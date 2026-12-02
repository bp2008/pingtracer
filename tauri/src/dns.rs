//! Resolving host names to the address to ping.

use crate::ping::simulated;
use std::net::{IpAddr, ToSocketAddrs};

/// Resolves a host string (a name or an address, or a `sim:` simulated host) to an address and a display name.
///
/// `prefer_ipv4`: choose an IPv4 address when the name has both kinds.  `keep`: the address currently pinged for this host,
/// if any; it is returned again while the name still resolves to it (among the addresses of the preferred family), so that a
/// name with several addresses in rotating order does not switch servers each time it is resolved.
pub fn resolve_host(host: &str, prefer_ipv4: bool, keep: Option<IpAddr>) -> Result<(IpAddr, String), String> {
	let host = host.trim();
	if simulated::is_simulated_host(host) {
		return Ok((IpAddr::V4(simulated::DESTINATION), host.to_string()));
	}
	// Addresses may be written with brackets, as in URLs.
	if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
		return Ok((ip, ip.to_string()));
	}
	let addresses: Vec<IpAddr> = match (host, 0u16).to_socket_addrs() {
		Ok(it) => {
			let mut list = Vec::new();
			for a in it {
				if !list.contains(&a.ip()) {
					list.push(a.ip());
				}
			}
			list
		}
		Err(e) => {
			// Windows hides the addresses of a family the computer has no global address for, so a name with only IPv6
			// addresses "does not exist" on a computer without IPv6 internet.  Query DNS directly so the host is monitored
			// anyway and its graph shows that it is unreachable.
			let mut list = query_dns(host, true);
			if list.is_empty() {
				list = query_dns(host, false);
			}
			if list.is_empty() {
				return Err(format!("Unable to resolve \"{host}\": {e}"));
			}
			list
		}
	};
	let preferred: Vec<IpAddr> = addresses.iter().copied().filter(|a| a.is_ipv4() == prefer_ipv4).collect();
	let candidates = if preferred.is_empty() { addresses } else { preferred };
	let ip = match keep {
		Some(k) if candidates.contains(&k) => k,
		_ => *candidates.first().ok_or_else(|| format!("Unable to resolve \"{host}\": no addresses found."))?,
	};
	Ok((ip, format!("{host} [{ip}]")))
}

/// Queries DNS directly for A (or AAAA, if `ipv6`) records, through the Windows DNS client.  Empty if there are none or the
/// query failed.
#[cfg(windows)]
fn query_dns(host: &str, ipv6: bool) -> Vec<IpAddr> {
	use std::net::{Ipv4Addr, Ipv6Addr};
	use windows_sys::Win32::NetworkManagement::Dns::{DNS_QUERY_STANDARD, DNS_RECORDW, DNS_TYPE_A, DNS_TYPE_AAAA, DnsFree, DnsFreeRecordList, DnsQuery_W};
	let wanted = if ipv6 { DNS_TYPE_AAAA } else { DNS_TYPE_A };
	// Windows APIs take UTF-16 strings ending with a zero.
	let name: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
	let mut found = Vec::new();
	// SAFETY: DnsQuery_W fills `list` with a linked list of records that stays valid until DnsFree.
	unsafe {
		let mut list: *mut DNS_RECORDW = std::ptr::null_mut();
		if DnsQuery_W(name.as_ptr(), wanted, DNS_QUERY_STANDARD, std::ptr::null_mut(), &mut list as *mut _ as *mut _, std::ptr::null_mut()) != 0 {
			return found;
		}
		let mut rec = list;
		while !rec.is_null() {
			let r = &*rec;
			// Skip the CNAME records of the chain.
			if r.wType == wanted {
				if ipv6 {
					found.push(IpAddr::V6(Ipv6Addr::from(r.Data.AAAA.Ip6Address.IP6Byte)));
				} else {
					found.push(IpAddr::V4(Ipv4Addr::from(r.Data.A.IpAddress.to_ne_bytes())));
				}
			}
			rec = r.pNext;
		}
		if !list.is_null() {
			DnsFree(list as *const _, DnsFreeRecordList);
		}
	}
	found
}

#[cfg(not(windows))]
fn query_dns(_host: &str, _ipv6: bool) -> Vec<IpAddr> {
	Vec::new()
}
