//! Reading a miner's own local API: hashrate, shares, power.

use super::*;

/// What a miner's API says, normalised.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MinerStats {
    /// Hashes per second.
    pub hashrate_hs: Option<f64>,
    pub accepted: Option<u64>,
    pub rejected: Option<u64>,
    /// GPU board power as the miner reports it, W (sum over GPUs).
    pub power_w: Option<f64>,
    pub uptime_s: Option<f64>,
}

/// A JSON number, or a string holding one; never NaN or infinite. The one
/// number reader for what pools and miners answer (`profit` may use it too).
pub(crate) fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).filter(|x| x.is_finite())
}

pub(super) fn u(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| num(v).filter(|x| *x >= 0.0).map(|x| x as u64))
}

/// `"Mh/s"` → 1e6 etc.
pub(super) fn unit_scale(unit: &str) -> f64 {
    match unit.trim().chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('k') => 1e3,
        Some('m') => 1e6,
        Some('g') => 1e9,
        Some('t') => 1e12,
        Some('p') => 1e15,
        _ => 1.0,
    }
}

pub(super) fn sum<I: IntoIterator<Item = Option<f64>>>(it: I) -> Option<f64> {
    it.into_iter().flatten().fold(None, |acc, x| Some(acc.unwrap_or(0.0) + x))
}

/// Parse a miner's API answer.
pub fn parse_stats(kind: MinerKind, v: &Value) -> MinerStats {
    match kind {
        MinerKind::None | MinerKind::Custom => MinerStats::default(),
        MinerKind::LolMiner => {
            // GET / → {"Session":{"Uptime"},"Workers":[{"Power"}],"Algorithms":[{"Total_Performance",
            // "Performance_Unit","Performance_Factor","Total_Accepted","Total_Rejected"}]}
            let algo = &v["Algorithms"][0];
            let factor = num(&algo["Performance_Factor"])
                .unwrap_or_else(|| unit_scale(algo["Performance_Unit"].as_str().unwrap_or("")));
            MinerStats {
                hashrate_hs: num(&algo["Total_Performance"]).map(|h| h * factor),
                accepted: u(&algo["Total_Accepted"]),
                rejected: u(&algo["Total_Rejected"]),
                power_w: v["Workers"].as_array().and_then(|w| sum(w.iter().map(|w| num(&w["Power"])))),
                uptime_s: num(&v["Session"]["Uptime"]),
            }
        }
        MinerKind::OneZeroMiner => {
            // GET / → {"uptime_seconds","algos":[{"name","total_hashrate","pool_hashrate",
            // "total_accepted_shares","total_rejected_shares"}],"devices":[{"power"}]}
            // Only `algos[].pool_hashrate` is documented; the rest is read leniently.
            let algo = &v["algos"][0];
            let pick = |keys: &[&str]| keys.iter().find_map(|k| num(&algo[*k]));
            MinerStats {
                hashrate_hs: pick(&["total_hashrate", "hashrate", "pool_hashrate"]),
                accepted: ["total_accepted_shares", "accepted_shares", "accepted"].iter().find_map(|k| u(&algo[*k])),
                rejected: ["total_rejected_shares", "rejected_shares", "rejected"].iter().find_map(|k| u(&algo[*k])),
                power_w: v["devices"].as_array().and_then(|d| sum(d.iter().map(|d| num(&d["power"])))),
                uptime_s: num(&v["uptime_seconds"]).or_else(|| num(&v["uptime"])),
            }
        }
        MinerKind::SrbMiner => {
            // GET / → {"mining_time","gpu_devices":[..],"algorithms":[{"name","hashrate":{"now"|"gpu":{"total"}},
            // "shares":{"accepted","rejected"}}]} (field names as HiveOS's SRBMiner parser reads them)
            let algo = &v["algorithms"][0];
            let h = &algo["hashrate"];
            MinerStats {
                hashrate_hs: num(&h["now"]).or_else(|| num(&h["gpu"]["total"])).or_else(|| num(&h["total"])),
                accepted: u(&algo["shares"]["accepted"]),
                rejected: u(&algo["shares"]["rejected"]),
                power_w: v["gpu_devices"]
                    .as_array()
                    .and_then(|d| sum(d.iter().map(|d| num(&d["asic_power"]).or_else(|| num(&d["power"]))))),
                uptime_s: num(&v["mining_time"]).or_else(|| num(&v["miner_uptime"])),
            }
        }
        MinerKind::Xmrig => {
            // GET /1/summary → {"uptime","hashrate":{"total":[10s,60s,15m]},
            // "results":{"shares_good","shares_total"}}
            let total = &v["hashrate"]["total"];
            let good = u(&v["results"]["shares_good"]);
            MinerStats {
                hashrate_hs: num(&total[0]).or_else(|| num(&total[1])),
                accepted: good,
                rejected: u(&v["results"]["shares_total"]).zip(good).map(|(t, g)| t.saturating_sub(g)),
                power_w: None,
                uptime_s: num(&v["uptime"]),
            }
        }
    }
}

/// 12_345_678 H/s → (12.35, "MH/s").
pub fn scale_hashrate(hs: f64) -> (f64, &'static str) {
    const UNITS: [(f64, &str); 5] = [(1e15, "PH/s"), (1e12, "TH/s"), (1e9, "GH/s"), (1e6, "MH/s"), (1e3, "kH/s")];
    UNITS.iter().find(|(s, _)| hs >= *s).map_or((hs, "H/s"), |(s, n)| (hs / s, n))
}

impl WorkStat {
    /// The value for the history. A hashrate is in H/s there, whatever unit
    /// it is shown in: 950 MH/s and 1.05 GH/s belong on one scale.
    pub fn plain_value(&self) -> f64 {
        self.unit.split_once("H/").map_or(self.value, |(prefix, _)| self.value * unit_scale(prefix))
    }
}

impl MinerStats {
    pub fn work_stats(&self) -> Vec<WorkStat> {
        let stat = |id: &str, label: &str, value: f64, unit: &str| WorkStat {
            id: id.into(),
            label: label.into(),
            value,
            unit: unit.into(),
        };
        let mut out = Vec::new();
        if let Some(h) = self.hashrate_hs {
            let (v, unit) = scale_hashrate(h);
            out.push(stat("hashrate", "Hashrate", v, unit));
        }
        if let Some(a) = self.accepted {
            out.push(stat("accepted", "Accepted shares", a as f64, ""));
        }
        if let Some(r) = self.rejected {
            out.push(stat("rejected", "Rejected shares", r as f64, ""));
        }
        if let Some(p) = self.power_w {
            out.push(stat("miner_power", "Power (miner)", p, "W"));
        }
        if let (Some(h), Some(p)) = (self.hashrate_hs, self.power_w.filter(|p| *p > 1.0)) {
            let (v, unit) = scale_hashrate(h / p);
            out.push(stat("efficiency", "Efficiency", v, &format!("{}/W", unit.trim_end_matches("/s"))));
        }
        out
    }
}

/// `GET http://127.0.0.1:<port><path>` with short timeouts. Local only.
pub fn http_get_json(port: u16, path: &str, timeout: Duration) -> Result<Value, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("API not reachable: {e}"))?;
    s.set_read_timeout(Some(timeout)).and_then(|_| s.set_write_timeout(Some(timeout))).map_err(|e| e.to_string())?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let raw = read_answer(s).map_err(|e| format!("API read failed: {e}"))?;
    let (head, body) = split_answer(&raw).ok_or("API answer has no HTTP header")?;
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(format!("API answered HTTP {status}"));
    }
    let body = if is_chunked(&head) { dechunk(body)? } else { body.to_vec() };
    serde_json::from_slice(&body).map_err(|e| format!("API answer is not JSON: {e}"))
}

/// Read until the answer is whole or the miner closes the connection: some
/// keep it open although they are asked not to.
fn read_answer(s: TcpStream) -> std::io::Result<Vec<u8>> {
    let mut s = s.take(4 << 20);
    let (mut raw, mut part) = (Vec::new(), [0; 16 << 10]);
    while !is_whole(&raw) {
        match s.read(&mut part)? {
            0 => break,
            n => raw.extend_from_slice(&part[..n]),
        }
    }

    Ok(raw)
}

fn is_whole(raw: &[u8]) -> bool {
    let Some((head, body)) = split_answer(raw) else { return false };
    let length = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse::<usize>().ok());

    if is_chunked(&head) {
        body.ends_with(b"0\r\n\r\n") && dechunk(body).is_ok()
    } else {
        length.is_some_and(|n| body.len() >= n)
    }
}

/// The header in lower case, and the body.
fn split_answer(raw: &[u8]) -> Option<(String, &[u8])> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;

    Some((String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase(), &raw[end + 4..]))
}

fn is_chunked(head: &str) -> bool {
    head.contains("transfer-encoding: chunked")
}

pub(super) fn dechunk(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = b.windows(2).position(|w| w == b"\r\n").ok_or("bad chunked body")?;
        let size_str = String::from_utf8_lossy(&b[..line_end]);
        let size =
            usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16).map_err(|_| "bad chunk size")?;
        b = &b[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size {
            return Err("truncated chunked body".into());
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
}
