//! Snapshots of the running processes (ToolHelp) and of the TCP connection table (IP Helper).  Neither needs special
//! rights.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
	GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP_STATE_SYN_SENT, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
	MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};

/// Every running process: (id, executable file name).
pub fn processes() -> Vec<(u32, String)> {
	let mut list = Vec::new();
	// SAFETY: the snapshot handle is closed below; PROCESSENTRY32W is plain data with its size filled in as required.
	unsafe {
		let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
		if snap == INVALID_HANDLE_VALUE {
			return list;
		}
		let mut e: PROCESSENTRY32W = std::mem::zeroed();
		e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
		let mut ok = Process32FirstW(snap, &mut e) != 0;
		while ok {
			let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
			list.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
			ok = Process32NextW(snap, &mut e) != 0;
		}
		CloseHandle(snap);
	}
	list
}

/// An open TCP connection (established, or still connecting).
#[derive(Clone, Copy, Debug)]
pub struct TcpConnection {
	pub pid: u32,
	pub remote: SocketAddr,
}

/// Every open TCP connection of every process, IPv4 and IPv6.
pub fn tcp_connections() -> Vec<TcpConnection> {
	let mut list = Vec::new();
	let open = |state: u32| state == MIB_TCP_STATE_ESTAB as u32 || state == MIB_TCP_STATE_SYN_SENT as u32;
	if let Some(buf) = read_table(AF_INET as u32) {
		// SAFETY: the buffer holds a MIB_TCPTABLE_OWNER_PID with dwNumEntries rows, as GetExtendedTcpTable wrote it.
		unsafe {
			let t = buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID;
			let rows = std::slice::from_raw_parts(std::ptr::addr_of!((*t).table) as *const MIB_TCPROW_OWNER_PID, (*t).dwNumEntries as usize);
			for r in rows.iter().filter(|r| open(r.dwState)) {
				let ip = Ipv4Addr::from(r.dwRemoteAddr.to_ne_bytes());
				list.push(TcpConnection { pid: r.dwOwningPid, remote: SocketAddr::new(IpAddr::V4(ip), port(r.dwRemotePort)) });
			}
		}
	}
	if let Some(buf) = read_table(AF_INET6 as u32) {
		// SAFETY: as above, for the IPv6 table.
		unsafe {
			let t = buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID;
			let rows = std::slice::from_raw_parts(std::ptr::addr_of!((*t).table) as *const MIB_TCP6ROW_OWNER_PID, (*t).dwNumEntries as usize);
			for r in rows.iter().filter(|r| open(r.dwState)) {
				let ip = Ipv6Addr::from(r.ucRemoteAddr).to_canonical();
				list.push(TcpConnection { pid: r.dwOwningPid, remote: SocketAddr::new(ip, port(r.dwRemotePort)) });
			}
		}
	}
	list
}

/// A port as the table stores it: in network byte order, in the low 16 bits.
fn port(v: u32) -> u16 {
	u16::from_be(v as u16)
}

/// Reads one address family's table into an 8-byte aligned buffer.
fn read_table(family: u32) -> Option<Vec<u64>> {
	let mut size: u32 = 0;
	for _ in 0..5 {
		let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
		let mut len = (buf.len() * 8) as u32;
		// SAFETY: `len` is the buffer's size in bytes; the function writes at most that much.
		let r = unsafe { GetExtendedTcpTable(buf.as_mut_ptr() as *mut _, &mut len, 0, family, TCP_TABLE_OWNER_PID_ALL, 0) };
		if r == NO_ERROR {
			return Some(buf);
		}
		if r != ERROR_INSUFFICIENT_BUFFER {
			return None;
		}
		// The table can grow between calls.
		size = len + 4096;
	}
	None
}

#[cfg(test)]
mod tests {
	#[test]
	fn lists_processes_and_connections() {
		let procs = super::processes();
		assert!(procs.iter().any(|(pid, _)| *pid == std::process::id()), "this process is listed");
		// Open a TCP connection to a local listener so the table has a known row.
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let addr = listener.local_addr().unwrap();
		let _client = std::net::TcpStream::connect(addr).unwrap();
		let conns = super::tcp_connections();
		assert!(conns.iter().any(|c| c.pid == std::process::id() && c.remote == addr), "{conns:?}");
	}
}
