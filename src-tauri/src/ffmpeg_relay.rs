use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use bytes::Bytes;
use futures_util::stream;
use rand::RngCore;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{Mutex, RwLock};
use tokio::time::{timeout, Duration};

use crate::dns_doh::{is_ipv4, now_ms, DnsDoh};

const START_BUDGET_MS: u64 = 28_000;
const MAX_SESSIONS: usize = 12;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelaySession {
    pub url: String,
    pub headers: HashMap<String, String>,
    pub proxy_url: String,
    pub audio: usize,
    pub hevc: bool,
    pub container: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct RelayQuery {
    pub start: Option<f64>,
    pub a: Option<usize>,
    pub aac: Option<String>,
}

#[derive(Clone, Debug)]
struct Plan {
    audio: usize,
    aac: bool,
    bsf: bool,
    via_proxy: bool,
}

struct ActiveProcess {
    gen_id: u64,
    child: Child,
}

#[derive(Clone)]
pub struct FfmpegRelay {
    pub dns: DnsDoh,
    ffmpeg_path: Arc<RwLock<Option<String>>>,
    exec_state: Arc<RwLock<String>>,
    exec_error: Arc<RwLock<String>>,
    sessions: Arc<RwLock<HashMap<String, RelaySession>>>,
    session_order: Arc<RwLock<Vec<String>>>,
    active_child: Arc<Mutex<Option<ActiveProcess>>>,
    next_gen: Arc<AtomicU64>,
    latest_req_gen: Arc<AtomicU64>,
    relay_port: Arc<AtomicU64>,
    relay_log: Arc<RwLock<Vec<String>>>,
}

impl FfmpegRelay {
    pub fn new(dns: DnsDoh) -> Self {
        Self {
            dns,
            ffmpeg_path: Arc::new(RwLock::new(None)),
            exec_state: Arc::new(RwLock::new("pending".to_string())),
            exec_error: Arc::new(RwLock::new(String::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            session_order: Arc::new(RwLock::new(Vec::new())),
            active_child: Arc::new(Mutex::new(None)),
            next_gen: Arc::new(AtomicU64::new(1)),
            latest_req_gen: Arc::new(AtomicU64::new(0)),
            relay_port: Arc::new(AtomicU64::new(0)),
            relay_log: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub async fn set_port(&self, port: u16) {
        self.relay_port.store(port as u64, Ordering::Relaxed);
    }

    pub fn port(&self) -> u16 {
        self.relay_port.load(Ordering::Relaxed) as u16
    }

    pub async fn probe_executable(&self) {
        let mut candidates: Vec<PathBuf> = Vec::new();

        if let Ok(p) = std::env::var("XUPER_FFMPEG") {
            if !p.trim().is_empty() {
                candidates.push(PathBuf::from(p.trim()));
            }
        }
        if let Ok(p) = std::env::var("FFMPEG_PATH") {
            if !p.trim().is_empty() {
                candidates.push(PathBuf::from(p.trim()));
            }
        }

        if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
            let m = PathBuf::from(manifest_dir);
            candidates.push(m.join("binaries").join("ffmpeg-x86_64-pc-windows-msvc.exe"));
            candidates.push(m.join("binaries").join("ffmpeg.exe"));
            candidates.push(m.join("binaries").join("ffmpeg"));
            if let Some(root) = m.parent() {
                candidates.push(root.join("tools").join("vendor").join("ffmpeg.exe"));
                candidates.push(root.join("tools").join("vendor").join("ffmpeg"));
            }
        }

        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for ancestor in [
                    Some(dir),
                    dir.parent(),
                    dir.parent().and_then(|p| p.parent()),
                    dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()),
                ]
                .into_iter()
                .flatten()
                {
                    candidates.push(ancestor.join("ffmpeg.exe"));
                    candidates.push(ancestor.join("ffmpeg-x86_64-pc-windows-msvc.exe"));
                    candidates.push(ancestor.join("ffmpeg"));
                    candidates.push(ancestor.join("binaries").join("ffmpeg.exe"));
                    candidates.push(ancestor.join("binaries").join("ffmpeg-x86_64-pc-windows-msvc.exe"));
                    candidates.push(ancestor.join("binaries").join("ffmpeg"));
                    candidates.push(ancestor.join("src-tauri").join("binaries").join("ffmpeg-x86_64-pc-windows-msvc.exe"));
                    candidates.push(ancestor.join("tools").join("vendor").join("ffmpeg.exe"));
                }
            }
        }

        if cfg!(windows) {
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                let local_p = PathBuf::from(&local);
                candidates.push(local_p.join("XuperTV").join("runtime").join("ffmpeg.exe"));
                candidates.push(
                    local_p
                        .join("Microsoft")
                        .join("WinGet")
                        .join("Links")
                        .join("ffmpeg.exe"),
                );
                let winget_pkgs = local_p.join("Microsoft").join("WinGet").join("Packages");
                if let Ok(entries) = std::fs::read_dir(&winget_pkgs) {
                    for entry in entries.flatten() {
                        let pkg_dir = entry.path();
                        if pkg_dir.to_string_lossy().to_ascii_lowercase().contains("ffmpeg") {
                            candidates.push(pkg_dir.join("ffmpeg.exe"));
                            if let Ok(sub1) = std::fs::read_dir(&pkg_dir) {
                                for s1 in sub1.flatten() {
                                    let p1 = s1.path();
                                    candidates.push(p1.join("ffmpeg.exe"));
                                    candidates.push(p1.join("bin").join("ffmpeg.exe"));
                                }
                            }
                        }
                    }
                }
            }
            candidates.push(PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe"));
            candidates.push(PathBuf::from("ffmpeg.exe"));
        }

        candidates.push(PathBuf::from("ffmpeg"));

        for cand in candidates {
            let cand_str = cand.to_string_lossy().to_string();
            if Self::verify_bin(&cand).await {
                *self.ffmpeg_path.write().await = Some(cand_str.clone());
                *self.exec_state.write().await = "ok".to_string();
                *self.exec_error.write().await = String::new();
                self.push_log(&format!("ffmpeg ok ({})", cand_str)).await;
                return;
            }
        }

        *self.ffmpeg_path.write().await = None;
        *self.exec_state.write().await = "missing".to_string();
        *self.exec_error.write().await =
            "No se encontró ffmpeg sidecar ni ffmpeg en PATH".to_string();
        self.push_log("ffmpeg no disponible").await;
    }

    async fn verify_bin(path: &PathBuf) -> bool {
        let mut cmd = Command::new(path);
        cmd.arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        match timeout(Duration::from_secs(4), cmd.status()).await {
            Ok(Ok(status)) => status.success(),
            _ => false,
        }
    }

    pub async fn available(&self) -> bool {
        let st = self.exec_state.read().await.clone();
        if st == "ok" {
            return true;
        }
        if st == "pending" {
            self.probe_executable().await;
            return self.exec_state.read().await.as_str() == "ok";
        }
        false
    }

    pub async fn path_str(&self) -> String {
        self.ffmpeg_path.read().await.clone().unwrap_or_default()
    }

    fn safe_line(t: &str) -> String {
        let url_re = Regex::new(r"(?i)https?://\S+").unwrap();
        let tok_re = Regex::new(r"[A-Za-z0-9+/=_-]{28,}").unwrap();
        let s1 = url_re.replace_all(t, "[url]");
        let s2 = tok_re.replace_all(&s1, "[token]");
        s2.chars().take(150).collect()
    }

    async fn push_log(&self, line: &str) {
        let mut log = self.relay_log.write().await;
        log.push(Self::safe_line(line));
        while log.len() > 40 {
            log.remove(0);
        }
    }

    pub async fn state(&self) -> Value {
        let st = self.exec_state.read().await.clone();
        let err = self.exec_error.read().await.clone();
        let p = self.path_str().await;
        let running = self.active_child.lock().await.is_some();
        let log_all = self.relay_log.read().await;
        let start = log_all.len().saturating_sub(14);
        let tail: Vec<String> = log_all[start..].to_vec();
        json!({
            "state": st,
            "error": err,
            "path": p,
            "running": running,
            "log": tail
        })
    }

    pub async fn stop_current(&self) {
        let mut guard = self.active_child.lock().await;
        if let Some(mut proc_wrap) = guard.take() {
            let _ = proc_wrap.child.start_kill();
        }
    }

    pub async fn register(
        &self,
        url: &str,
        headers: HashMap<String, String>,
        proxy_url: &str,
        audio: usize,
        hevc: bool,
        container: &str,
    ) -> String {
        let mut buf = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut buf);
        let token = hex::encode(buf);
        let cont = if container == "ts" { "ts" } else { "mp4" };

        let sess = RelaySession {
            url: url.to_string(),
            headers,
            proxy_url: proxy_url.to_string(),
            audio,
            hevc,
            container: cont.to_string(),
            created_at: now_ms(),
        };

        {
            let mut map = self.sessions.write().await;
            let mut ord = self.session_order.write().await;
            map.insert(token.clone(), sess);
            ord.push(token.clone());
            while ord.len() > MAX_SESSIONS {
                let oldest = ord.remove(0);
                map.remove(&oldest);
            }
        }

        let port = self.port();
        if cont == "ts" {
            format!("http://127.0.0.1:{}/t/{}.ts", port, token)
        } else {
            format!("http://127.0.0.1:{}/s/{}.mp4", port, token)
        }
    }

    fn split_headers(headers: &HashMap<String, String>) -> (Option<String>, String) {
        let mut ua: Option<String> = None;
        let mut rest = String::new();
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") {
                ua = Some(v.clone());
            } else {
                rest.push_str(&format!("{}: {}\r\n", k, v));
            }
        }
        (ua, rest)
    }

    async fn resolve_for_ffmpeg(
        &self,
        raw_url: &str,
        headers: &HashMap<String, String>,
    ) -> (String, HashMap<String, String>) {
        let Ok(mut parsed) = url::Url::parse(raw_url) else {
            return (raw_url.to_string(), headers.clone());
        };
        let scheme = parsed.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return (raw_url.to_string(), headers.clone());
        }
        let Some(host) = parsed.host_str().map(|s| s.to_string()) else {
            return (raw_url.to_string(), headers.clone());
        };
        if is_ipv4(&host) || host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") {
            return (raw_url.to_string(), headers.clone());
        }

        if let Ok(ip) = self.dns.resolve_ip(&host, true).await {
            if !ip.is_empty() && ip != host {
                let mut new_headers = HashMap::new();
                for (k, v) in headers {
                    if !k.eq_ignore_ascii_case("host") {
                        new_headers.insert(k.clone(), v.clone());
                    }
                }
                let host_hdr = match parsed.port() {
                    Some(p) => format!("{}:{}", host, p),
                    None => host.clone(),
                };
                new_headers.insert("Host".to_string(), host_hdr);
                let _ = parsed.set_host(Some(&ip));
                self.push_log(&format!("CDN resuelto por DoH para ffmpeg: {} -> {}", host, ip))
                    .await;
                return (parsed.to_string(), new_headers);
            }
        }

        (raw_url.to_string(), headers.clone())
    }

    fn build_args(
        input_url: &str,
        headers: &HashMap<String, String>,
        start_sec: f64,
        plan: &Plan,
        hevc: bool,
        container: &str,
    ) -> Vec<String> {
        let is_ts = container == "ts";
        let (ua, rest) = if plan.via_proxy {
            (None, String::new())
        } else {
            Self::split_headers(headers)
        };

        let mut args = vec![
            "-hide_banner".to_string(),
            "-loglevel".to_string(),
            "warning".to_string(),
            "-nostdin".to_string(),
            "-probesize".to_string(),
            "1024K".to_string(),
            "-analyzeduration".to_string(),
            "1000000".to_string(),
        ];

        let lower = input_url.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            args.push("-rw_timeout".to_string());
            args.push("15000000".to_string());
            if !plan.via_proxy {
                args.extend([
                    "-reconnect".into(),
                    "1".into(),
                    "-reconnect_streamed".into(),
                    "1".into(),
                    "-reconnect_delay_max".into(),
                    "4".into(),
                    "-reconnect_at_eof".into(),
                    "0".into(),
                ]);
            }
            if lower.starts_with("https://") {
                args.push("-tls_verify".to_string());
                args.push("0".to_string());
            }
            if let Some(u) = ua {
                args.push("-user_agent".to_string());
                args.push(u);
            }
            if !rest.is_empty() {
                args.push("-headers".to_string());
                args.push(rest);
            }
        }

        if start_sec > 0.0 {
            args.push("-ss".to_string());
            args.push(format!("{}", start_sec.floor() as u64));
        }

        args.push("-i".to_string());
        args.push(input_url.to_string());
        args.push("-map".to_string());
        args.push("0:v:0".to_string());

        let transcode_hevc = hevc && !is_ts;
        let audio_map_opt = format!("0:a:{}?", plan.audio);

        if transcode_hevc {
            args.extend([
                "-map".into(),
                audio_map_opt,
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "ultrafast".into(),
                "-tune".into(),
                "zerolatency".into(),
                "-crf".into(),
                "23".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-af".into(),
                "aresample=async=1".into(),
                "-c:a".into(),
                "aac".into(),
                "-ac".into(),
                "2".into(),
                "-b:a".into(),
                "160k".into(),
                "-ar".into(),
                "48000".into(),
            ]);
        } else if plan.aac {
            args.extend([
                "-map".into(),
                audio_map_opt,
                "-c:v".into(),
                "copy".into(),
                "-af".into(),
                "aresample=async=1".into(),
                "-c:a".into(),
                "aac".into(),
                "-ac".into(),
                "2".into(),
                "-b:a".into(),
                "160k".into(),
                "-ar".into(),
                "48000".into(),
            ]);
        } else {
            let audio_map_strict = if plan.audio == 0 {
                "0:a:0?".to_string()
            } else {
                format!("0:a:{}", plan.audio)
            };
            args.extend(["-map".into(), audio_map_strict, "-c".into(), "copy".into()]);
            if !is_ts && plan.bsf {
                args.extend(["-bsf:a".into(), "aac_adtstoasc".into()]);
            }
        }

        if !is_ts {
            args.extend(["-avoid_negative_ts".into(), "make_zero".into()]);
        }

        args.extend(["-flush_packets".into(), "1".into()]);
        if is_ts {
            args.extend([
                "-mpegts_flags".into(),
                "+resend_headers".into(),
                "-f".into(),
                "mpegts".into(),
                "pipe:1".into(),
            ]);
        } else {
            args.extend([
                "-movflags".into(),
                "frag_keyframe+empty_moov+default_base_moof".into(),
                "-f".into(),
                "mp4".into(),
                "pipe:1".into(),
            ]);
        }
        args
    }

    pub async fn handle_stream(
        &self,
        method: Method,
        token: String,
        query: RelayQuery,
    ) -> Response {
        let token_clean = token
            .trim_end_matches(".mp4")
            .trim_end_matches(".ts")
            .to_string();

        let sess = self.sessions.read().await.get(&token_clean).cloned();
        let Some(sess) = sess else {
            return (
                StatusCode::NOT_FOUND,
                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                "not found",
            )
                .into_response();
        };

        let is_ts = sess.container == "ts";
        let mime = if is_ts { "video/mp2t" } else { "video/mp4" };

        if method == Method::HEAD {
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::ACCEPT_RANGES, "none"),
                    (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                ],
                Body::empty(),
            )
                .into_response();
        }

        if !self.available().await {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [
                    (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                    (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                ],
                "ffmpeg no disponible en este equipo",
            )
                .into_response();
        }
        let bin_path = self.path_str().await;

        let start_sec = query.start.unwrap_or(0.0).max(0.0);
        let audio_idx = query.a.unwrap_or(sess.audio);
        let force_aac = query.aac.as_deref() == Some("1");

        let mut plans: Vec<Plan> = Vec::new();
        let push_plan = |plans: &mut Vec<Plan>, audio: usize, aac: bool, bsf: bool| {
            if !sess.proxy_url.is_empty() {
                plans.push(Plan {
                    audio,
                    aac,
                    bsf,
                    via_proxy: true,
                });
            }
            plans.push(Plan {
                audio,
                aac,
                bsf,
                via_proxy: false,
            });
        };

        if force_aac {
            push_plan(&mut plans, audio_idx, true, false);
        } else if is_ts {
            push_plan(&mut plans, audio_idx, false, true);
            push_plan(&mut plans, 0, true, false);
        } else {
            push_plan(&mut plans, audio_idx, false, true);
            push_plan(&mut plans, audio_idx, true, false);
        }

        let req_gen = self.latest_req_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.stop_current().await;
        let deadline = now_ms() + START_BUDGET_MS;

        for (idx, plan) in plans.iter().enumerate() {
            if self.latest_req_gen.load(Ordering::SeqCst) != req_gen {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                    "superseded",
                )
                    .into_response();
            }
            let now = now_ms();
            if now >= deadline {
                break;
            }

            let (input_url, input_headers) = if plan.via_proxy && !sess.proxy_url.is_empty() {
                (sess.proxy_url.clone(), HashMap::new())
            } else {
                self.resolve_for_ffmpeg(&sess.url, &sess.headers).await
            };

            let args = Self::build_args(
                &input_url,
                &input_headers,
                start_sec,
                plan,
                sess.hevc,
                &sess.container,
            );

            self.push_log(&format!(
                "ffmpeg plan {}/{} ({}{})",
                idx + 1,
                plans.len(),
                if plan.via_proxy { "proxy" } else { "directo" },
                if plan.aac { " AAC" } else { " copia" }
            ))
            .await;

            let mut cmd = Command::new(&bin_path);
            cmd.args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    self.push_log(&format!("no se pudo lanzar ffmpeg: {}", e)).await;
                    continue;
                }
            };

            let mut stdout = match child.stdout.take() {
                Some(s) => s,
                None => {
                    let _ = child.start_kill();
                    continue;
                }
            };

            if let Some(mut stderr) = child.stderr.take() {
                let relay_clone = self.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = stderr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let msg = String::from_utf8_lossy(&buf[..n]).trim().to_string();
                        if !msg.is_empty() {
                            relay_clone.push_log(&format!("ffmpeg: {}", msg)).await;
                        }
                    }
                });
            }

            let cap_ms = if idx == 0 { 10_000 } else { 8_000 };
            let wait_ms = (deadline.saturating_sub(now_ms())).min(cap_ms).max(4_000);

            let mut first_buf = vec![0u8; 64 * 1024];
            let first_read = timeout(Duration::from_millis(wait_ms), stdout.read(&mut first_buf)).await;

            if self.latest_req_gen.load(Ordering::SeqCst) != req_gen {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                    "superseded",
                )
                    .into_response();
            }

            match first_read {
                Ok(Ok(n)) if n > 0 => {
                    first_buf.truncate(n);
                    let first_bytes = Bytes::from(first_buf);
                    let gen_id = self.next_gen.fetch_add(1, Ordering::Relaxed);
                    {
                        let mut guard = self.active_child.lock().await;
                        if self.latest_req_gen.load(Ordering::SeqCst) != req_gen {
                            drop(guard);
                            let _ = child.start_kill();
                            let _ = child.wait().await;
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
                                "superseded",
                            )
                                .into_response();
                        }
                        if let Some(mut prev) = guard.take() {
                            let _ = prev.child.start_kill();
                        }
                        *guard = Some(ActiveProcess { gen_id, child });
                    }

                    struct StreamState {
                        first: Option<Bytes>,
                        stdout: ChildStdout,
                        buf: Vec<u8>,
                        relay: FfmpegRelay,
                        gen_id: u64,
                    }

                    impl Drop for StreamState {
                        fn drop(&mut self) {
                            let relay = self.relay.clone();
                            let gen_id = self.gen_id;
                            tokio::spawn(async move {
                                let mut guard = relay.active_child.lock().await;
                                if let Some(ref mut proc_wrap) = *guard {
                                    if proc_wrap.gen_id == gen_id {
                                        let _ = proc_wrap.child.start_kill();
                                        *guard = None;
                                    }
                                }
                            });
                        }
                    }

                    let state = StreamState {
                        first: Some(first_bytes),
                        stdout,
                        buf: vec![0u8; 64 * 1024],
                        relay: self.clone(),
                        gen_id,
                    };

                    let byte_stream = stream::unfold(state, |mut st| async move {
                        if let Some(b) = st.first.take() {
                            return Some((Ok::<Bytes, std::io::Error>(b), st));
                        }
                        match st.stdout.read(&mut st.buf).await {
                            Ok(0) => None,
                            Ok(n) => Some((Ok(Bytes::copy_from_slice(&st.buf[..n])), st)),
                            Err(e) => Some((Err(e), st)),
                        }
                    });

                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, mime)
                        .header(header::ACCEPT_RANGES, "none")
                        .header(header::CACHE_CONTROL, "no-cache")
                        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                        .body(Body::from_stream(byte_stream))
                        .unwrap();
                }
                _ => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    continue;
                }
            }
        }

        self.push_log("ningún plan de ffmpeg arrancó dentro del tiempo; devolviendo 502")
            .await;
        (
            StatusCode::BAD_GATEWAY,
            [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
            "ffmpeg relay timeout",
        )
            .into_response()
    }
}

pub fn relay_routes(relay: FfmpegRelay) -> Router {
    Router::new()
        .route("/s/:file", get(serve_relay_file))
        .route("/t/:file", get(serve_relay_file))
        .route("/relay/:file", get(serve_relay_file))
        .route("/abort", get(abort_relay))
        .route("/media/abort", get(abort_relay))
        .with_state(relay)
}

async fn serve_relay_file(
    method: Method,
    Path(file): Path<String>,
    Query(query): Query<RelayQuery>,
    State(relay): State<FfmpegRelay>,
) -> Response {
    relay.handle_stream(method, file, query).await
}

async fn abort_relay(State(relay): State<FfmpegRelay>) -> Response {
    relay.latest_req_gen.fetch_add(1, Ordering::SeqCst);
    relay.stop_current().await;
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        "aborted",
    )
        .into_response()
}
