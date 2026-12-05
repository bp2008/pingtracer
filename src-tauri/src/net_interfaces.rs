//! This computer's network adapters and their addresses, for choosing where the web interface listens.
//!
//! An adapter's id is what .NET's `NetworkInterface.Id` returns, so the .NET build's saved `nic:` entries keep working:
//! the adapter's GUID on Windows, its name (such as `eth0`) elsewhere.

use std::net::IpAddr;

pub struct NetInterface {
	pub id: String,
	/// The name the user knows it by ("Ethernet", "Wi-Fi"; the same as the id outside Windows).
	pub name: String,
	/// The driver's description on Windows; empty elsewhere.
	pub description: String,
	pub is_up: bool,
	pub is_loopback: bool,
	pub addresses: Vec<IpAddr>,
}

impl NetInterface {
	/// The addresses that can be listened on: IPv4, and IPv6 other than link-local (which would need a scope id that
	/// changes with the adapter).
	pub fn listenable_addresses(&self) -> impl Iterator<Item = IpAddr> + '_ {
		self.addresses.iter().copied().filter(|a| match a {
			IpAddr::V4(_) => true,
			IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
		})
	}
}

#[cfg(windows)]
pub fn list() -> Vec<NetInterface> {
	use windows_sys::Win32::NetworkManagement::IpHelper::{
		GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
	};
	use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

	const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
	const IF_OPER_STATUS_UP: i32 = 1;
	const ERROR_BUFFER_OVERFLOW: u32 = 111;

	// u64 elements keep the buffer aligned for the structures written into it.
	let mut size: u32 = 16 * 1024;
	let mut buf: Vec<u64>;
	loop {
		buf = vec![0u64; (size as usize).div_ceil(8)];
		// SAFETY: the buffer is `size` bytes long, and the function writes no more than that.
		let r = unsafe {
			GetAdaptersAddresses(
				AF_UNSPEC as u32,
				GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
				std::ptr::null(),
				buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
				&mut size,
			)
		};
		if r == 0 {
			break;
		}
		if r != ERROR_BUFFER_OVERFLOW {
			crate::logger::info(format!("Unable to list the network adapters (error {r})."));
			return Vec::new();
		}
	}

	/// A zero-terminated UTF-16 string.
	unsafe fn wide(p: *const u16) -> String {
		if p.is_null() {
			return String::new();
		}
		let mut n = 0;
		// SAFETY (for the caller): p points to a zero-terminated string.
		unsafe {
			while *p.add(n) != 0 {
				n += 1;
			}
			String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
		}
	}

	let mut result = Vec::new();
	let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
	// SAFETY: a linked list in `buf`, written by GetAdaptersAddresses; every pointer in it points into the buffer.
	unsafe {
		while !p.is_null() {
			let a = &*p;
			let id = if a.AdapterName.is_null() {
				String::new()
			} else {
				std::ffi::CStr::from_ptr(a.AdapterName as *const std::ffi::c_char).to_string_lossy().into_owned()
			};
			let mut addresses = Vec::new();
			let mut u = a.FirstUnicastAddress;
			while !u.is_null() {
				let sa = (*u).Address.lpSockaddr;
				if !sa.is_null() {
					match (*sa).sa_family {
						AF_INET => {
							let sin = &*(sa as *const SOCKADDR_IN);
							addresses.push(IpAddr::from(u32::from_be(sin.sin_addr.S_un.S_addr).to_be_bytes()));
						}
						AF_INET6 => {
							let sin6 = &*(sa as *const SOCKADDR_IN6);
							addresses.push(IpAddr::from(sin6.sin6_addr.u.Byte));
						}
						_ => {}
					}
				}
				u = (*u).Next;
			}
			result.push(NetInterface {
				id,
				name: wide(a.FriendlyName),
				description: wide(a.Description),
				is_up: a.OperStatus == IF_OPER_STATUS_UP,
				is_loopback: a.IfType == IF_TYPE_SOFTWARE_LOOPBACK,
				addresses,
			});
			p = a.Next;
		}
	}
	result
}

#[cfg(unix)]
pub fn list() -> Vec<NetInterface> {
	use std::collections::BTreeMap;
	let mut by_name: BTreeMap<String, NetInterface> = BTreeMap::new();
	let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
	// SAFETY: getifaddrs allocates the list, which is freed below.
	if unsafe { libc::getifaddrs(&mut ifap) } != 0 {
		return Vec::new();
	}
	let mut p = ifap;
	// SAFETY: walking the list getifaddrs returned.
	unsafe {
		while !p.is_null() {
			let ifa = &*p;
			let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
			let flags = ifa.ifa_flags as libc::c_int;
			let e = by_name.entry(name.clone()).or_insert_with(|| NetInterface {
				id: name.clone(),
				name: name.clone(),
				description: String::new(),
				is_up: flags & libc::IFF_UP != 0,
				is_loopback: flags & libc::IFF_LOOPBACK != 0,
				addresses: Vec::new(),
			});
			let sa = ifa.ifa_addr;
			if !sa.is_null() {
				match (*sa).sa_family as libc::c_int {
					libc::AF_INET => {
						let sin = &*(sa as *const libc::sockaddr_in);
						e.addresses.push(IpAddr::from(u32::from_be(sin.sin_addr.s_addr).to_be_bytes()));
					}
					libc::AF_INET6 => {
						let sin6 = &*(sa as *const libc::sockaddr_in6);
						e.addresses.push(IpAddr::from(sin6.sin6_addr.s6_addr));
					}
					_ => {}
				}
			}
			p = ifa.ifa_next;
		}
		libc::freeifaddrs(ifap);
	}
	by_name.into_values().collect()
}
