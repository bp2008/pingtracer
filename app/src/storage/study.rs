//! Storage size study (docs/storage.md, "Sizes"): encodes real and synthetic data with the real encoders, batched as the
//! writer batches them, and prints the bytes per hop per day of each tier.  Run with
//! `cargo test --release storage::study -- --ignored --nocapture` (set PT_DATA to a data folder to include real data).

use super::codec::*;
use super::frame::encode_frame;
use super::records::RTT_LOST;
use super::session::SessionMode;
use super::stats::{NO_ADDR, Stats};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const DAY: i64 = 86_400_000;

/// One host's pings: (ttl, pings with addresses as IPs).
type HostData = Vec<(u8, Vec<(i64, u16, Option<IpAddr>)>)>;

#[derive(Default, Debug, Clone, Copy)]
struct Sizes {
	raw: u64,
	m1: u64,
	m15: u64,
	h1: u64,
	pings: u64,
}

fn desc(key: &str, mode: SessionMode) -> HostDesc {
	HostDesc { slot: 1, key: key.into(), mode, display_name: key.into(), interval_ms: 500, timeout_ms: 4000, dest_ttl: 0, targets: vec![], replied: vec![] }
}

/// Encodes a configuration's data (hosts with their series) over [t0, t1) the way the writer does.
fn encode_all(hosts: &[(HostDesc, HostData)], t0: i64, t1: i64) -> Sizes {
	let mut s = Sizes::default();
	// Full resolution: one frame a minute.
	let mut t = t0;
	while t < t1 {
		let e = (t + 60_000).min(t1);
		let mut addrs = AddrTable::default();
		let mut b = RawBatch { hosts: hosts.iter().map(|h| h.0.clone()).collect(), ..Default::default() };
		for (hi, (_, series)) in hosts.iter().enumerate() {
			for (ttl, pings) in series {
				let a = pings.partition_point(|p| p.0 < t);
				let z = pings.partition_point(|p| p.0 < e);
				if a == z {
					continue;
				}
				let pings = pings[a..z].iter().map(|p| RawPing { time: p.0, rtt: p.1, addr: p.2.map_or(NO_ADDR, |ip| addrs.id(ip, None)) }).collect();
				b.series.push(RawSeries { host: hi, ttl: *ttl, pings });
			}
		}
		s.pings += b.series.iter().map(|x| x.pings.len() as u64).sum::<u64>();
		b.addrs = addrs.entries;
		s.raw += encode_frame(FRAME_RAW, t, e, &b.encode(t), Some(5)).len() as u64;
		t = e;
	}
	// Summaries: 1-minute buckets in frames of 15 minutes; 15-minute and 1-hour buckets in frames of a day.
	for (bucket, frame_ms, out) in [(60_000, 15 * 60_000, &mut s.m1), (900_000, DAY, &mut s.m15), (3_600_000, DAY, &mut s.h1)] {
		let mut t = t0.div_euclid(frame_ms) * frame_ms;
		while t < t1 {
			let e = t + frame_ms;
			let mut addrs = AddrTable::default();
			let mut b = SummaryBatch { bucket_ms: bucket, hosts: hosts.iter().map(|h| h.0.clone()).collect(), ..Default::default() };
			for (hi, (_, series)) in hosts.iter().enumerate() {
				for (ttl, pings) in series {
					let a = pings.partition_point(|p| p.0 < t);
					let z = pings.partition_point(|p| p.0 < e);
					let mut buckets: BTreeMap<i64, Stats> = BTreeMap::new();
					for p in &pings[a..z] {
						let id = p.2.map_or(NO_ADDR, |ip| addrs.id(ip, None));
						buckets.entry(p.0.div_euclid(bucket)).or_default().add(p.1, id);
					}
					if !buckets.is_empty() {
						b.series.push(SummarySeries { host: hi, ttl: *ttl, buckets: buckets.into_iter().collect() });
					}
				}
			}
			// Only the addresses buckets name go into the table: rebuild it from the buckets' choices.
			let mut used = AddrTable::default();
			for ser in &mut b.series {
				for (_, st) in &mut ser.buckets {
					if st.addr != NO_ADDR {
						st.addr = used.id(addrs.entries[st.addr as usize].ip, None);
					}
				}
			}
			b.addrs = used.entries;
			if !b.series.is_empty() {
				*out += encode_frame(FRAME_SUMMARY, t, e, &b.encode(t), Some(9)).len() as u64;
			}
			t = e;
		}
	}
	s
}

fn hop_days(hosts: &[(HostDesc, HostData)], days: f64) -> f64 {
	hosts.iter().map(|h| h.1.len()).sum::<usize>() as f64 * days
}

fn report(name: &str, s: Sizes, hop_days: f64) {
	let per = |b: u64| b as f64 / hop_days;
	println!(
		"{name:<44} raw {:>8.0} B  1m {:>6.0} B  15m {:>5.0} B  1h {:>5.0} B  per hop-day  ({:.1} B/ping raw; {:.0} hop-days)",
		per(s.raw),
		per(s.m1),
		per(s.m15),
		per(s.h1),
		s.raw as f64 / s.pings.max(1) as f64,
		hop_days
	);
	// A year and ten years of the tiers kept that long, for 100 such hop series.
	let year = 365.0 * 100.0;
	let y1 = per(s.raw) * 0.0 + per(s.m1) * 31.0 * 100.0 + per(s.m15) * year + per(s.h1) * year;
	let y10 = per(s.m1) * 31.0 * 100.0 + per(s.m15) * year + per(s.h1) * year * 10.0;
	println!("{:<44} 100 hop series: summaries after 1 year {:.1} MB, after 10 years {:.1} MB (plus 30 days of full resolution: {:.0} MB)", "", y1 / 1e6, y10 / 1e6, per(s.raw) * 30.0 * 100.0 / 1e6);
}

struct Rng(u64);
impl Rng {
	fn next(&mut self) -> u64 {
		self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
		self.0 >> 33
	}
	fn unit(&mut self) -> f64 {
		self.next() as f64 / (1u64 << 31) as f64
	}
}

#[derive(Clone, Copy)]
enum Scenario {
	Quiet,
	FlapEveryPing,
	RandomAddressEveryPing,
	LossyAndSpiky,
}

/// A 15-hop traceroute pinged every 500 ms for `days` days.
fn synthetic(scenario: Scenario, days: i64) -> Vec<(HostDesc, HostData)> {
	let mut rng = Rng(42);
	let t0 = 1_765_000_000_000 / DAY * DAY;
	let mut series = Vec::new();
	for ttl in 1..=15u8 {
		let base_rtt = 1 + ttl as u16 * 3;
		let a = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, ttl as u16, 0, 0, 0, 0, 1));
		let b = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, ttl as u16, 0, 0, 0, 0, 2));
		let mut pings = Vec::with_capacity((days * 172_800) as usize);
		let mut t = t0 + ttl as i64;
		let mut k = 0u64;
		while t < t0 + days * DAY {
			let (lost, rtt, addr) = match scenario {
				Scenario::Quiet => (rng.next() % 2000 == 0, base_rtt + (rng.next() % 3) as u16, a),
				Scenario::FlapEveryPing => (rng.next() % 2000 == 0, base_rtt + (rng.next() % 3) as u16, if k % 2 == 0 { a } else { b }),
				Scenario::RandomAddressEveryPing => {
					let r = rng.next();
					(r % 2000 == 0, base_rtt + (r % 3) as u16, IpAddr::V4(Ipv4Addr::from((rng.next() as u32) | 0x0A00_0000)))
				}
				Scenario::LossyAndSpiky => {
					let lost = rng.unit() < 0.05;
					let spike = rng.unit() < 0.1;
					(lost, if spike { base_rtt + (rng.next() % 900) as u16 } else { base_rtt + (rng.next() % 20) as u16 }, a)
				}
			};
			pings.push((t, if lost { RTT_LOST } else { rtt }, if lost { None } else { Some(addr) }));
			t += 500;
			k += 1;
		}
		series.push((ttl, pings));
	}
	vec![(desc("synthetic.example", SessionMode::TraceRoute), series)]
}

#[test]
#[ignore]
fn study() {
	let days = 7;
	for (name, sc) in [
		("synthetic: quiet", Scenario::Quiet),
		("synthetic: 2 addresses alternating every ping", Scenario::FlapEveryPing),
		("synthetic: a new address every ping", Scenario::RandomAddressEveryPing),
		("synthetic: 5% loss, 10% spikes", Scenario::LossyAndSpiky),
	] {
		let hosts = synthetic(sc, days);
		let t0 = hosts[0].1[0].1[0].0 / DAY * DAY;
		let s = encode_all(&hosts, t0, t0 + days * DAY);
		report(name, s, hop_days(&hosts, days as f64));
	}
	let Ok(root) = std::env::var("PT_DATA") else { return };
	let root = std::path::PathBuf::from(root);
	for guid in ["4a48c8f0-b1a0-4b8c-a7f5-91a80728028d", "b91e13da-4638-418c-a532-5007042ccb61", "8497a185-bf9e-4a11-8912-67d5b1e8afc4"] {
		// In by-guid since 3.0.0-a5's release, in the data folder itself before.
		let dir = Some(super::config_data::config_dir(&root, guid)).filter(|d| d.is_dir()).unwrap_or_else(|| root.join(guid));
		let mut by_host: BTreeMap<String, (HostDesc, BTreeMap<u8, Vec<(i64, u16, Option<IpAddr>)>>)> = BTreeMap::new();
		let mut v4_bytes = 0u64;
		let mut files: Vec<_> = super::data_file::data_files_in(&dir);
		files.sort();
		for p in files {
			let Ok(r) = super::reader::load(&p) else { continue };
			v4_bytes += std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
			let s = r.session;
			let st = s.lock();
			let entry = by_host.entry(st.host_key.clone()).or_insert_with(|| (desc(&st.host_key, st.mode), BTreeMap::new()));
			for h in st.hops() {
				let mut out = Vec::new();
				let mut cursor = 0;
				h.copy_stable_records(&mut cursor, i64::MAX, &mut out);
				let v = entry.1.entry(h.ttl).or_default();
				for x in out {
					v.push((s.start_unix_ms + x.time_ms, x.rtt, st.addresses.address(x.addr)));
				}
			}
		}
		let hosts: Vec<(HostDesc, HostData)> = by_host
			.into_values()
			.map(|(d, m)| {
				let series = m
					.into_iter()
					.map(|(ttl, mut v)| {
						v.sort_by_key(|p| p.0);
						(ttl, v)
					})
					.collect();
				(d, series)
			})
			.collect();
		let t0 = hosts.iter().flat_map(|h| h.1.iter()).filter_map(|s| s.1.first()).map(|p| p.0).min().unwrap_or(0);
		let t1 = hosts.iter().flat_map(|h| h.1.iter()).filter_map(|s| s.1.last()).map(|p| p.0 + 1).max().unwrap_or(0);
		let s = encode_all(&hosts, t0, t1);
		// Hop-days of actual data: pings / 172800 per hop at 500 ms.
		let hd = s.pings as f64 / 172_800.0;
		report(&format!("real: {guid:.8} (v4 files: {:.1} MB)", v4_bytes as f64 / 1e6), s, hd);
	}
}
