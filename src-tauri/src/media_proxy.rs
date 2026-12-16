use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::StreamExt;
use rand::RngCore;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::dns_doh::{is_ipv4, now_ms, DnsDoh};

const MAX_TOKENS: usize = 6;
const MAX_SUBTITLES: usize = 12;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupMedia {
    pub url: String,
    pub headers: HashMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct HlsSeqState {
    pub is_live: bool,
    pub hls_seq_map: HashMap<String, u64>,
    pub hls_seq_next: Option<u64>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct StreamEntry {
    pub url: String,
    pub backup_urls: Vec<BackupMedia>,
    pub backup_index: usize,
    pub headers: HashMap<String, String>,
    pub duration: f64,
    pub resolved_ip: String,
    pub is_live: bool,
    pub is_247: bool,
    pub mask_sni: bool,
    pub manifest_count: u64,
    pub child_ips: HashMap<String, String>,
    pub hls_state: HlsSeqState,
    pub gen_id: u64,
    pub created_at: u64,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SubtitleEntry {
    pub url: String,
    pub resolved_ip: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HlsNote {
    pub at: u64,
    pub segs: usize,
    pub out: usize,
    #[serde(rename = "type")]
    pub kind: String,
    pub end: u8,
    pub tgt: f64,
    pub ms: String,
    pub oms: String,
    pub st: String,
    pub l247: u8,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SegNote {
    pub at: u64,
    pub p: String,
    pub code: u16,
    pub len: u64,
    pub ms: u64,
    pub err: String,
}

#[derive(Clone, Debug, Default)]
pub struct ProxyStats {
    pub reqs: u64,
    pub errors: u64,
    pub timeouts: u64,
    pub bad_status: u64,
    pub last_error: String,
    pub last_status: u16,
    pub last_at: u64,
    pub hls: Vec<HlsNote>,
    pub seg: Vec<SegNote>,
}

#[derive(Clone)]
pub struct MediaProxy {
    pub dns: DnsDoh,
    port: Arc<AtomicU64>,
    tokens: Arc<RwLock<HashMap<String, StreamEntry>>>,
    token_order: Arc<RwLock<Vec<String>>>,
    subtitles: Arc<RwLock<HashMap<String, SubtitleEntry>>>,
    subtitle_order: Arc<RwLock<Vec<String>>>,
    stats: Arc<RwLock<ProxyStats>>,
    active_gen: Arc<AtomicU64>,
}

impl MediaProxy {
    pub fn new(dns: DnsDoh) -> Self {
        Self {
            dns,
            port: Arc::new(AtomicU64::new(0)),
            tokens: Arc::new(RwLock::new(HashMap::new())),
            token_order: Arc::new(RwLock::new(Vec::new())),
            subtitles: Arc::new(RwLock::new(HashMap::new())),
            subtitle_order: Arc::new(RwLock::new(Vec::new())),
            stats: Arc::new(RwLock::new(ProxyStats::default())),
            active_gen: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn set_port(&self, port: u16) {
        self.port.store(port as u64, Ordering::Relaxed);
    }

    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed) as u16
    }

    pub fn base_url(&self) -> String {
        let p = self.port();
        if p == 0 {
            String::new()
        } else {
            format!("http://127.0.0.1:{}", p)
        }
    }

    fn random_token24() -> String {
        let mut buf = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut buf);
        hex::encode(buf)
    }

    pub fn kill_active_streams(&self) {
        self.active_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub async fn add_stream(
        &self,
        url: &str,
        headers: HashMap<String, String>,
        duration: f64,
        resolved_ip: &str,
        backups: Vec<BackupMedia>,
        is_live: bool,
        is_247: bool,
    ) -> String {
        let token = Self::random_token24();
        let gen_id = self.active_gen.load(Ordering::Relaxed);
        let entry = StreamEntry {
            url: url.to_string(),
            backup_urls: backups,
            backup_index: 0,
            headers,
            duration,
            resolved_ip: resolved_ip.to_string(),
            is_live,
            is_247,
            mask_sni: false,
            manifest_count: 0,
            child_ips: HashMap::new(),
            hls_state: HlsSeqState {
                is_live,
                hls_seq_map: HashMap::new(),
                hls_seq_next: None,
            },
            gen_id,
            created_at: now_ms(),
        };

        {
            let mut map = self.tokens.write().await;
            let mut order = self.token_order.write().await;
            map.insert(token.clone(), entry);
            order.push(token.clone());
            while order.len() > MAX_TOKENS {
                let old = order.remove(0);
                map.remove(&old);
            }
        }

        token
    }

    pub async fn add_subtitle(&self, url: &str) -> String {
        let token = Self::random_token24();
        let entry = SubtitleEntry {
            url: url.to_string(),
            resolved_ip: String::new(),
            created_at: now_ms(),
        };
        {
            let mut map = self.subtitles.write().await;
            let mut order = self.subtitle_order.write().await;
            map.insert(token.clone(), entry);
            order.push(token.clone());
            while order.len() > MAX_SUBTITLES {
                let old = order.remove(0);
                map.remove(&old);
            }
        }
        format!("{}/sub/{}.srt", self.base_url(), token)
    }

    pub async fn stats(&self) -> Value {
        let st = self.stats.read().await;
        json!({
            "reqs": st.reqs,
            "errors": st.errors,
            "timeouts": st.timeouts,
            "badStatus": st.bad_status,
            "lastError": st.last_error,
            "lastStatus": st.last_status,
            "lastAt": st.last_at,
            "hls": st.hls,
            "seg": st.seg,
        })
    }

    fn is_cachefly_ip(ip: &str) -> bool {
        ip.starts_with("66.225.") || ip.starts_with("205.234.") || ip.starts_with("167.99.")
    }

    fn is_cachefly_host(host: &str, ip: &str) -> bool {
        if Self::is_cachefly_ip(ip) {
            return true;
        }
        let lower = host.to_ascii_lowercase();
        ["swzablvpm", "kyalbhxgw", "m3x8o50te", "qnrgmzpcw", "faolmbghu"]
            .iter()
            .any(|p| lower.contains(p))
    }

    async fn resolve_host_ip(&self, target_url: &str, cached_ip: &str) -> String {
        if !cached_ip.is_empty() && is_ipv4(cached_ip) {
            return cached_ip.to_string();
        }
        let Ok(parsed) = url::Url::parse(target_url) else {
            return String::new();
        };
        let Some(host) = parsed.host_str() else {
            return String::new();
        };
        if is_ipv4(host) {
            return host.to_string();
        }
        if let Some(hit) = self.dns.cached(host).await {
            if !hit.ips.is_empty() {
                return self.dns.dial(host, &hit.ips).await;
            }
        }
        match self.dns.resolve_ip(host, true).await {
            Ok(ip) if !ip.is_empty() && is_ipv4(&ip) => ip,
            _ => String::new(),
        }
    }

    fn hls_child_url(&self, token: &str, base_url: &str, rel: &str) -> String {
        let trimmed = rel.trim();
        if trimmed.is_empty() || trimmed.starts_with("data:") {
            return trimmed.to_string();
        }
        let resolved = match url::Url::parse(base_url).and_then(|b| b.join(trimmed)) {
            Ok(u) => u.to_string(),
            Err(_) => trimmed.to_string(),
        };
        let b64 = URL_SAFE_NO_PAD.encode(resolved.as_bytes());
        format!("{}/hls/{}/{}", self.base_url(), token, b64)
    }

    async fn note_hls(&self, orig_lines: &[String], is_247: bool, out_text: &str) {
        let mut segs = 0usize;
        let mut kind = "LIVE".to_string();
        let mut target = 0.0f64;
        let mut ms = String::new();
        let mut endlist = 0u8;
        let mut start_tag = String::new();

        for line in orig_lines {
            if !line.is_empty() && !line.starts_with('#') {
                segs += 1;
            } else if let Some(rest) = line.strip_prefix("#EXT-X-PLAYLIST-TYPE:") {
                kind = rest.trim().to_string();
            } else if line.starts_with("#EXT-X-ENDLIST") {
                endlist = 1;
            } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
                target = rest.trim().parse::<f64>().unwrap_or(0.0);
            } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                ms = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("#EXT-X-START:") {
                start_tag = rest.trim().to_string();
            }
        }

        let mut out_segs = 0usize;
        let mut out_ms = ms.clone();
        for line in out_text.lines() {
            let t = line.trim();
            if !t.is_empty() && !t.starts_with('#') {
                out_segs += 1;
            } else if let Some(rest) = t.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                out_ms = rest.trim().to_string();
            }
        }

        let note = HlsNote {
            at: now_ms(),
            segs,
            out: out_segs,
            kind: kind.chars().take(8).collect(),
            end: endlist,
            tgt: target,
            ms: ms.chars().take(14).collect(),
            oms: out_ms.chars().take(14).collect(),
            st: start_tag.chars().take(22).collect(),
            l247: if is_247 { 1 } else { 0 },
        };

        let mut st = self.stats.write().await;
        st.hls.push(note);
        while st.hls.len() > 6 {
            st.hls.remove(0);
        }
    }

    pub fn rewrite_hls_manifest(
        &self,
        raw: &str,
        token: &str,
        base_url: &str,
        is_247: bool,
        seq_state: &mut HlsSeqState,
    ) -> (String, Vec<String>) {
        let cleaned = raw.trim_start_matches('\u{FEFF}');
        let orig_lines: Vec<String> = cleaned.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
        let uri_re = Regex::new(r#"URI=(?:"([^"]+)"|'([^']+)')"#).unwrap();

        let mut lines: Vec<String> = orig_lines
            .iter()
            .map(|s| {
                if s.is_empty() {
                    s.clone()
                } else if !s.starts_with('#') {
                    self.hls_child_url(token, base_url, s)
                } else if s.contains("URI=") {
                    uri_re
                        .replace_all(s, |caps: &regex::Captures| {
                            if let Some(m) = caps.get(1) {
                                format!("URI=\"{}\"", self.hls_child_url(token, base_url, m.as_str()))
                            } else if let Some(m) = caps.get(2) {
                                format!("URI='{}'", self.hls_child_url(token, base_url, m.as_str()))
                            } else {
                                caps[0].to_string()
                            }
                        })
                        .to_string()
                } else {
                    s.clone()
                }
            })
            .collect();

        let mut finite = false;
        let mut is_master = false;
        let mut target = 0.0f64;
        let mut seg_starts: Vec<usize> = Vec::new();

        for (idx, s) in lines.iter().enumerate() {
            if s.starts_with("#EXT-X-PLAYLIST-TYPE:VOD") || s.starts_with("#EXT-X-ENDLIST") {
                finite = true;
            }
            if s.contains("-STREAM-INF") || s.starts_with("#EXT-X-MEDIA:") {
                is_master = true;
            }
            if let Some(rest) = s.strip_prefix("#EXT-X-TARGETDURATION:") {
                if let Ok(v) = rest.trim().parse::<f64>() {
                    target = v;
                }
            }
            if s.starts_with("#EXTINF") {
                seg_starts.push(idx);
            }
        }

        // Canales 24/7 en vivo: ventana corta estable + #EXT-X-START:TIME-OFFSET=-15
        if is_247 && !finite {
            if seg_starts.len() >= 5 {
                let denom = if target > 0.0 { target } else { 5.0 };
                let mut drop = (10.0 / denom).ceil() as usize;
                drop = drop.clamp(1, 3);
                if drop > seg_starts.len() - 3 {
                    drop = seg_starts.len() - 3;
                }
                if drop > 0 {
                    let cut_at = seg_starts[drop];
                    let mut head = lines[..seg_starts[0]].to_vec();
                    let mut key_tag = String::new();
                    let mut map_tag = String::new();
                    let mut disc_dropped = 0usize;

                    for line in &lines[seg_starts[0]..cut_at] {
                        if line.starts_with("#EXT-X-KEY:") {
                            key_tag = line.clone();
                        }
                        if line.starts_with("#EXT-X-MAP:") {
                            map_tag = line.clone();
                        }
                        if line.starts_with("#EXT-X-DISCONTINUITY") {
                            disc_dropped += 1;
                        }
                    }

                    for line in &mut head {
                        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                            let base_ms = rest.trim().parse::<usize>().unwrap_or(0);
                            *line = format!("#EXT-X-MEDIA-SEQUENCE:{}", base_ms + drop);
                        }
                        if let Some(rest) = line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:") {
                            let base_ds = rest.trim().parse::<usize>().unwrap_or(0);
                            *line = format!("#EXT-X-DISCONTINUITY-SEQUENCE:{}", base_ds + disc_dropped);
                        }
                    }
                    if !key_tag.is_empty() {
                        head.push(key_tag);
                    }
                    if !map_tag.is_empty() {
                        head.push(map_tag);
                    }
                    head.extend_from_slice(&lines[cut_at..]);
                    lines = head;
                }
            }

            let mut start_at: Option<usize> = None;
            let mut header_at: usize = 0;
            for (idx, s) in lines.iter().enumerate() {
                if s.starts_with("#EXT-X-START:") {
                    start_at = Some(idx);
                }
                if s.starts_with("#EXT-X-VERSION:")
                    || s.starts_with("#EXT-X-TARGETDURATION:")
                    || s.starts_with("#EXT-X-MEDIA-SEQUENCE:")
                    || s.starts_with("#EXT-X-PLAYLIST-TYPE:")
                {
                    header_at = idx;
                }
            }
            if let Some(sa) = start_at {
                lines.remove(sa);
                if sa < header_at {
                    header_at = header_at.saturating_sub(1);
                }
            }
            let insert_pos = (header_at + 1).min(lines.len());
            lines.insert(insert_pos, "#EXT-X-START:TIME-OFFSET=-15".to_string());
        }

        // Renumeración monotónica de #EXT-X-MEDIA-SEQUENCE para todos los canales en vivo
        if !finite && !is_master && seq_state.is_live {
            let mut seg_keys: Vec<String> = Vec::new();
            let mut occ: HashMap<String, usize> = HashMap::new();
            let mut ms_line_at: Option<usize> = None;

            for (idx, s) in lines.iter().enumerate() {
                if !s.is_empty() && !s.starts_with('#') {
                    let count = occ.entry(s.clone()).or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        seg_keys.push(format!("{}#{}", s, *count));
                    } else {
                        seg_keys.push(s.clone());
                    }
                }
                if s.starts_with("#EXT-X-MEDIA-SEQUENCE:") {
                    ms_line_at = Some(idx);
                }
            }

            if !seg_keys.is_empty() {
                if seq_state.hls_seq_next.is_none() {
                    let initial = ms_line_at
                        .and_then(|idx| lines[idx].strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(0);
                    seq_state.hls_seq_next = Some(initial);
                }

                for key in &seg_keys {
                    if !seq_state.hls_seq_map.contains_key(key) {
                        let next = seq_state.hls_seq_next.unwrap_or(0);
                        seq_state.hls_seq_map.insert(key.clone(), next);
                        seq_state.hls_seq_next = Some(next + 1);
                    }
                }

                let new_ms = *seq_state.hls_seq_map.get(&seg_keys[0]).unwrap_or(&0);
                if let Some(idx) = ms_line_at {
                    lines[idx] = format!("#EXT-X-MEDIA-SEQUENCE:{}", new_ms);
                } else {
                    let pos = 1.min(lines.len());
                    lines.insert(pos, format!("#EXT-X-MEDIA-SEQUENCE:{}", new_ms));
                }

                let cutoff = new_ms.saturating_sub(60);
                seq_state.hls_seq_map.retain(|_, v| *v >= cutoff);
            }
        }

        (lines.join("\n"), orig_lines)
    }

    fn apply_backup_to_url(cur_url: &str, backup_url: &str, is_hls_child: bool) -> String {
        if !is_hls_child {
            return backup_url.to_string();
        }
        let (Ok(mut child_parsed), Ok(backup_parsed)) =
            (url::Url::parse(cur_url), url::Url::parse(backup_url))
        else {
            return cur_url.to_string();
        };
        if let Some(b_host) = backup_parsed.host_str() {
            let _ = child_parsed.set_scheme(backup_parsed.scheme());
            let _ = child_parsed.set_host(Some(b_host));
            let _ = child_parsed.set_port(backup_parsed.port());
        }
        child_parsed.to_string()
    }

    #[allow(clippy::too_many_arguments)]
    async fn forward_request(
        &self,
        method: Method,
        req_headers: &HeaderMap,
        token: &str,
        target_url: String,
        base_headers: HashMap<String, String>,
        resolved_ip: String,
        backups: Vec<BackupMedia>,
        start_backup_idx: usize,
        entry_gen: u64,
        is_live: bool,
        is_247: bool,
        is_hls_child: bool,
    ) -> Response {
        let mut cur_url = target_url;
        let mut cur_headers = base_headers;
        let mut cur_ip = resolved_ip;
        let mut mask_sni = false;
        let mut retried_protocol = false;
        let mut dns_retried = false;
        let mut backup_idx = start_backup_idx.min(backups.len());
        let mut redirects = 0usize;

        let range_hdr = req_headers
            .get(header::RANGE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let if_range_hdr = req_headers
            .get(header::IF_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let t0 = now_ms();

        loop {
            if entry_gen < self.active_gen.load(Ordering::Relaxed) {
                return (
                    StatusCode::GONE,
                    [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                    "aborted",
                )
                    .into_response();
            }
            cur_ip = self.resolve_host_ip(&cur_url, &cur_ip).await;
            let Ok(orig_parsed) = url::Url::parse(&cur_url) else {
                return (
                    StatusCode::BAD_REQUEST,
                    [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                    "invalid upstream url",
                )
                    .into_response();
            };

            let host = orig_parsed.host_str().unwrap_or("").to_string();
            let orig_host_header = match orig_parsed.port() {
                Some(p) => format!("{}:{}", host, p),
                None => host.clone(),
            };
            let mut parsed = orig_parsed.clone();
            let mut is_https = parsed.scheme().eq_ignore_ascii_case("https");
            let use_mask = mask_sni && Self::is_cachefly_host(&host, &cur_ip);
            if use_mask {
                is_https = true;
                let _ = parsed.set_scheme("https");
                if parsed.port() == Some(80) {
                    let _ = parsed.set_port(Some(443));
                }
                let _ = parsed.set_host(Some("cachefly.net"));
            }
            let port = parsed
                .port_or_known_default()
                .unwrap_or(if is_https { 443 } else { 80 });
            let connect_host = if use_mask {
                "cachefly.net"
            } else {
                host.as_str()
            };
            let ip_target = if cur_ip.is_empty() { &host } else { &cur_ip };

            let client = match self
                .dns
                .build_streaming_client(connect_host, ip_target, port, 12_000, false)
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    let mut st = self.stats.write().await;
                    st.errors += 1;
                    st.last_error = e;
                    st.last_at = now_ms();
                    return (
                        StatusCode::BAD_GATEWAY,
                        [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                        "client build failed",
                    )
                        .into_response();
                }
            };

            let req_method = if method == Method::HEAD {
                reqwest::Method::HEAD
            } else {
                reqwest::Method::GET
            };
            let mut req_builder = client.request(req_method, parsed.as_str());
            for (k, v) in &cur_headers {
                if !k.eq_ignore_ascii_case("host") {
                    req_builder = req_builder.header(k.as_str(), v.as_str());
                }
            }
            if use_mask {
                req_builder = req_builder.header("Host", orig_host_header);
            }
            if let Some(ref r) = range_hdr {
                req_builder = req_builder.header("Range", r.as_str());
            }
            if let Some(ref ir) = if_range_hdr {
                req_builder = req_builder.header("If-Range", ir.as_str());
            }

            let resp_res: Result<reqwest::Response, (String, bool)> = match tokio::time::timeout(
                std::time::Duration::from_millis(15_000),
                req_builder.send(),
            )
            .await
            {
                Ok(Ok(r)) => Ok(r),
                Ok(Err(e)) => Err((e.to_string(), e.is_timeout())),
                Err(_) => Err(("upstream header timeout".to_string(), true)),
            };
            match resp_res {
                Ok(resp) => {
                    let status_code = resp.status().as_u16();
                    {
                        let mut st = self.stats.write().await;
                        st.reqs += 1;
                        st.last_status = status_code;
                        st.last_at = now_ms();
                        if status_code >= 400 {
                            st.bad_status += 1;
                        }
                    }

                    if matches!(status_code, 301 | 302 | 303 | 307 | 308) && redirects < 5 {
                        if let Some(loc) = resp
                            .headers()
                            .get(reqwest::header::LOCATION)
                            .and_then(|v| v.to_str().ok())
                        {
                            if let Ok(next_url) = orig_parsed.join(loc.trim()) {
                                redirects += 1;
                                cur_url = next_url.to_string();
                                cur_ip.clear();
                                mask_sni = false;
                                retried_protocol = false;
                                dns_retried = false;
                                continue;
                            }
                        }
                    }

                    if !mask_sni
                        && Self::is_cachefly_host(&host, &cur_ip)
                        && (status_code == 403 || status_code == 451)
                    {
                        mask_sni = true;
                        cur_ip.clear();
                        continue;
                    }

                    if !dns_retried
                        && !host.is_empty()
                        && !is_ipv4(&host)
                        && (status_code == 409 || (520..=530).contains(&status_code))
                    {
                        dns_retried = true;
                        self.dns.clear_cache(Some(&host)).await;
                        cur_ip.clear();
                        continue;
                    }

                    if status_code >= 400
                        && status_code != 416
                        && backup_idx < backups.len()
                    {
                        let b = &backups[backup_idx];
                        backup_idx += 1;
                        let next_url = Self::apply_backup_to_url(&cur_url, &b.url, is_hls_child);
                        let moved_host = next_url != cur_url || !is_hls_child;
                        if moved_host {
                            cur_url = next_url;
                            if !b.headers.is_empty() {
                                cur_headers = b.headers.clone();
                            }
                            cur_ip.clear();
                            retried_protocol = false;
                            mask_sni = false;
                            dns_retried = false;
                            redirects = 0;
                            if let Some(entry) = self.tokens.write().await.get_mut(token) {
                                entry.url = b.url.clone();
                                entry.backup_index = backup_idx;
                                if !b.headers.is_empty() {
                                    entry.headers = b.headers.clone();
                                }
                                entry.resolved_ip.clear();
                            }
                            continue;
                        }
                    }

                    if status_code >= 400 {
                        let body = if method == Method::HEAD {
                            Body::empty()
                        } else {
                            Body::from(resp.text().await.unwrap_or_default())
                        };
                        return Response::builder()
                            .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY))
                            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .header(header::CACHE_CONTROL, "no-cache, no-store")
                            .body(body)
                            .unwrap();
                    }

                    let ct_lower = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_ascii_lowercase();

                    let is_m3u8 = ct_lower.contains("mpegurl") || cur_url.contains(".m3u8");
                    let out_ct = if is_m3u8 {
                        "application/vnd.apple.mpegurl"
                    } else if ct_lower.contains("mp4") {
                        "video/mp4"
                    } else {
                        "video/mp2t"
                    };

                    let accept_ranges = resp
                        .headers()
                        .get(reqwest::header::ACCEPT_RANGES)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("bytes")
                        .to_string();
                    let content_length = resp
                        .headers()
                        .get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.to_string());
                    let content_range = resp
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.to_string());

                    if method == Method::HEAD {
                        let mut builder = Response::builder()
                            .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::OK))
                            .header(header::CONTENT_TYPE, out_ct)
                            .header(header::ACCEPT_RANGES, accept_ranges)
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .header(header::CACHE_CONTROL, "no-cache, no-store");
                        if let Some(cl) = content_length {
                            builder = builder.header(header::CONTENT_LENGTH, cl);
                        }
                        if let Some(cr) = content_range {
                            builder = builder.header(header::CONTENT_RANGE, cr);
                        }
                        return builder.body(Body::empty()).unwrap();
                    }

                    if is_m3u8 {
                        let body_text = match resp.text().await {
                            Ok(t) => t,
                            Err(_) => {
                                return (
                                    StatusCode::BAD_GATEWAY,
                                    [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                                    "manifest read error",
                                )
                                    .into_response();
                            }
                        };

                        let (rewritten, orig_lines) = {
                            let mut map = self.tokens.write().await;
                            if let Some(entry) = map.get_mut(token) {
                                entry.manifest_count += 1;
                                entry.hls_state.is_live = is_live;
                                self.rewrite_hls_manifest(
                                    &body_text,
                                    token,
                                    &cur_url,
                                    is_live && is_247,
                                    &mut entry.hls_state,
                                )
                            } else {
                                let mut tmp = HlsSeqState {
                                    is_live,
                                    hls_seq_map: HashMap::new(),
                                    hls_seq_next: None,
                                };
                                self.rewrite_hls_manifest(
                                    &body_text,
                                    token,
                                    &cur_url,
                                    is_live && is_247,
                                    &mut tmp,
                                )
                            }
                        };

                        self.note_hls(&orig_lines, is_live && is_247, &rewritten).await;

                        return Response::builder()
                            .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::OK))
                            .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")
                            .header(header::CONTENT_LENGTH, rewritten.len().to_string())
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .header(header::CACHE_CONTROL, "no-cache, no-store")
                            .body(Body::from(rewritten))
                            .unwrap();
                    }

                    if is_hls_child {
                        let len_u64 = content_length
                            .as_deref()
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0);
                        let mut st = self.stats.write().await;
                        let p_tail: String = cur_url
                            .chars()
                            .rev()
                            .take(26)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect();
                        st.seg.push(SegNote {
                            at: now_ms(),
                            p: p_tail,
                            code: status_code,
                            len: len_u64,
                            ms: now_ms().saturating_sub(t0),
                            err: String::new(),
                        });
                        while st.seg.len() > 12 {
                            st.seg.remove(0);
                        }
                    }

                    let active_gen_ref = self.active_gen.clone();
                    let stream = resp.bytes_stream().map(move |chunk| {
                        if entry_gen < active_gen_ref.load(Ordering::Relaxed) {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::ConnectionAborted,
                                "stream aborted",
                            ))
                        } else {
                            chunk.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                        }
                    });
                    let mut builder = Response::builder()
                        .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::OK))
                        .header(header::CONTENT_TYPE, out_ct)
                        .header(header::ACCEPT_RANGES, accept_ranges)
                        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                        .header(header::CACHE_CONTROL, "no-cache, no-store");
                    if let Some(cl) = content_length {
                        builder = builder.header(header::CONTENT_LENGTH, cl);
                    }
                    if let Some(cr) = content_range {
                        builder = builder.header(header::CONTENT_RANGE, cr);
                    }
                    return builder.body(Body::from_stream(stream)).unwrap();
                }
                Err((err_msg, is_timeout)) => {
                    {
                        let mut st = self.stats.write().await;
                        st.errors += 1;
                        if is_timeout {
                            st.timeouts += 1;
                        }
                        st.last_error = err_msg.chars().take(60).collect();
                        st.last_at = now_ms();
                    }

                    if !mask_sni && Self::is_cachefly_host(&host, &cur_ip) {
                        mask_sni = true;
                        cur_ip.clear();
                        continue;
                    }
                    if !retried_protocol
                        && (cur_url.starts_with("https://") || cur_url.starts_with("http://"))
                    {
                        retried_protocol = true;
                        dns_retried = false;
                        if cur_url.starts_with("https://") {
                            cur_url = format!("http://{}", &cur_url[8..]);
                        } else {
                            cur_url = format!("https://{}", &cur_url[7..]);
                        }
                        cur_ip.clear();
                        continue;
                    }
                    if !dns_retried && !host.is_empty() && !is_ipv4(&host) {
                        dns_retried = true;
                        self.dns.clear_cache(Some(&host)).await;
                        cur_ip.clear();
                        continue;
                    }
                    if backup_idx < backups.len() {
                        let b = &backups[backup_idx];
                        backup_idx += 1;
                        let next_url = Self::apply_backup_to_url(&cur_url, &b.url, is_hls_child);
                        let moved_host = next_url != cur_url || !is_hls_child;
                        if moved_host {
                            cur_url = next_url;
                            if !b.headers.is_empty() {
                                cur_headers = b.headers.clone();
                            }
                            cur_ip.clear();
                            retried_protocol = false;
                            mask_sni = false;
                            dns_retried = false;
                            redirects = 0;
                            if let Some(entry) = self.tokens.write().await.get_mut(token) {
                                entry.url = b.url.clone();
                                entry.backup_index = backup_idx;
                                if !b.headers.is_empty() {
                                    entry.headers = b.headers.clone();
                                }
                                entry.resolved_ip.clear();
                            }
                            continue;
                        }
                    }

                    return (
                        StatusCode::BAD_GATEWAY,
                        [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                        "upstream error",
                    )
                        .into_response();
                }
            }
        }
    }

    pub async fn handle_media(&self, method: Method, headers: HeaderMap, token: String, _file: Option<String>) -> Response {
        let entry = self.tokens.read().await.get(&token).cloned();
        let Some(entry) = entry else {
            return (
                StatusCode::GONE,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "expired",
            )
                .into_response();
        };
        if entry.gen_id < self.active_gen.load(Ordering::Relaxed) {
            return (
                StatusCode::GONE,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "aborted",
            )
                .into_response();
        }

        self.forward_request(
            method,
            &headers,
            &token,
            entry.url,
            entry.headers,
            entry.resolved_ip,
            entry.backup_urls,
            entry.backup_index,
            entry.gen_id,
            entry.is_live,
            entry.is_247,
            false,
        )
        .await
    }

    pub async fn handle_hls_child(
        &self,
        method: Method,
        headers: HeaderMap,
        token: String,
        b64: String,
    ) -> Response {
        let entry = self.tokens.read().await.get(&token).cloned();
        let Some(entry) = entry else {
            return (
                StatusCode::GONE,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "expired",
            )
                .into_response();
        };
        if entry.gen_id < self.active_gen.load(Ordering::Relaxed) {
            return (
                StatusCode::GONE,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "aborted",
            )
                .into_response();
        }

        let decoded = match URL_SAFE_NO_PAD.decode(b64.trim_end_matches('=')) {
            Ok(bytes) => String::from_utf8(bytes).unwrap_or_default(),
            Err(_) => String::new(),
        };

        let lower = decoded.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            return (
                StatusCode::BAD_REQUEST,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "invalid hls child",
            )
                .into_response();
        }

        let pinned_ip = if let Ok(parsed) = url::Url::parse(&decoded) {
            if let Some(ch_host) = parsed.host_str() {
                if let Some(ip) = entry.child_ips.get(ch_host) {
                    ip.clone()
                } else if let Some(hit) = self.dns.cached(ch_host).await {
                    hit.ips.first().cloned().unwrap_or_default()
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        self.forward_request(
            method,
            &headers,
            &token,
            decoded,
            entry.headers,
            pinned_ip,
            entry.backup_urls,
            entry.backup_index,
            entry.gen_id,
            entry.is_live,
            entry.is_247,
            true,
        )
        .await
    }

    pub async fn handle_subtitle(&self, file: String) -> Response {
        let token = file.trim_end_matches(".srt");
        let entry = self.subtitles.read().await.get(token).cloned();
        let Some(entry) = entry else {
            return (
                StatusCode::GONE,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "expired",
            )
                .into_response();
        };

        let Ok(parsed) = url::Url::parse(&entry.url) else {
            return (
                StatusCode::BAD_REQUEST,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "invalid subtitle url",
            )
                .into_response();
        };
        let host = parsed.host_str().unwrap_or("").to_string();
        let is_https = parsed.scheme().eq_ignore_ascii_case("https");
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if is_https { 443 } else { 80 });
        let ip = self.resolve_host_ip(&entry.url, &entry.resolved_ip).await;
        let ip_target = if ip.is_empty() { &host } else { &ip };

        let Ok(client) = self
            .dns
            .build_pinned_client(&host, ip_target, port, 20_000, true)
            .await
        else {
            return (
                StatusCode::BAD_GATEWAY,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "subtitle upstream error",
            )
                .into_response();
        };

        match client
            .get(parsed.as_str())
            .header("User-Agent", "Ranger/4.9.4-17294ac0")
            .header("Accept", "*/*")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let bytes = resp.bytes().await.unwrap_or_default();
                let mut hdrs = HeaderMap::new();
                hdrs.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                );
                hdrs.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
                hdrs.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=300"),
                );
                (StatusCode::OK, hdrs, bytes).into_response()
            }
            _ => (
                StatusCode::BAD_GATEWAY,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "subtitle upstream error",
            )
                .into_response(),
        }
    }
}

pub fn media_routes(proxy: MediaProxy) -> Router {
    Router::new()
        .route("/media/:token", get(serve_media_root))
        .route("/media/:token/:file", get(serve_media_file))
        .route("/hls/:token/:b64", get(serve_hls_child))
        .route("/sub/:file", get(serve_sub_file))
        .with_state(proxy)
}

async fn serve_media_root(
    method: Method,
    headers: HeaderMap,
    Path(token): Path<String>,
    State(proxy): State<MediaProxy>,
) -> Response {
    proxy.handle_media(method, headers, token, None).await
}

async fn serve_media_file(
    method: Method,
    headers: HeaderMap,
    Path((token, file)): Path<(String, String)>,
    State(proxy): State<MediaProxy>,
) -> Response {
    proxy.handle_media(method, headers, token, Some(file)).await
}

async fn serve_hls_child(
    method: Method,
    headers: HeaderMap,
    Path((token, b64)): Path<(String, String)>,
    State(proxy): State<MediaProxy>,
) -> Response {
    proxy.handle_hls_child(method, headers, token, b64).await
}

async fn serve_sub_file(
    Path(file): Path<String>,
    State(proxy): State<MediaProxy>,
) -> Response {
    proxy.handle_subtitle(file).await
}
