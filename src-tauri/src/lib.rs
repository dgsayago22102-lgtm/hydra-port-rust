mod dns_doh;
mod ffmpeg_relay;
mod media_proxy;
mod moviezone;
mod portal_api;
mod portal_crypto;
mod seeds;
mod tvplus;
mod updater;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tower_http::cors::{Any, CorsLayer};

use crate::dns_doh::{is_ipv4, now_ms, DnsDoh};
use crate::ffmpeg_relay::{relay_routes, FfmpegRelay};
use crate::media_proxy::{media_routes, BackupMedia, MediaProxy};
use crate::portal_api::PortalApi;
use crate::seeds::SeedManager;
use crate::updater::AppUpdater;

#[derive(Clone)]
pub struct AppState {
    pub portal: PortalApi,
    pub proxy: MediaProxy,
    pub relay: FfmpegRelay,
    pub updater: AppUpdater,
    pub app_handle: Option<AppHandle>,
    pub local_port: u16,
    pub start_ms: u64,
    pub live_log: Arc<RwLock<Vec<Value>>>,
    pub upstream_proxy: Arc<RwLock<Option<String>>>,
}

impl AppState {
    fn err_json(msg: &str) -> Value {
        json!({
            "returnValue": false,
            "errorText": msg,
            "errorCode": 1
        })
    }

    fn ok_json(mut val: Value) -> Value {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("returnValue".into(), json!(true));
        }
        val
    }

    fn param_str(params: &Value, key: &str) -> String {
        match params.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Bool(b)) => b.to_string(),
            _ => String::new(),
        }
    }

    fn param_u32(params: &Value, key: &str, default_val: u32) -> u32 {
        match params.get(key) {
            Some(Value::Number(n)) => n.as_u64().map(|v| v as u32).unwrap_or(default_val),
            Some(Value::String(s)) => s.trim().parse::<u32>().unwrap_or(default_val),
            _ => default_val,
        }
    }

    fn param_usize_opt(params: &Value, key: &str) -> Option<usize> {
        match params.get(key) {
            Some(Value::Number(n)) => n.as_u64().map(|v| v as usize),
            Some(Value::String(s)) => s.trim().parse::<usize>().ok(),
            _ => None,
        }
    }

    fn param_bool(params: &Value, key: &str) -> bool {
        match params.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => s.eq_ignore_ascii_case("true") || s == "1",
            Some(Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
            _ => false,
        }
    }

    fn parse_headers(val: Option<&Value>) -> HashMap<String, String> {
        let mut out = HashMap::new();
        if let Some(Value::Object(map)) = val {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    out.insert(k.clone(), s.to_string());
                }
            }
        }
        out
    }

    fn parse_backups(val: Option<&Value>) -> Vec<BackupMedia> {
        let mut out = Vec::new();
        if let Some(Value::Array(arr)) = val {
            for item in arr {
                if let Some(s) = item.as_str() {
                    out.push(BackupMedia {
                        url: s.to_string(),
                        headers: HashMap::new(),
                    });
                } else if let Some(u) = item.get("url").and_then(|v| v.as_str()) {
                    out.push(BackupMedia {
                        url: u.to_string(),
                        headers: Self::parse_headers(item.get("headers")),
                    });
                }
            }
        }
        out
    }

    fn audio_preference_kind(raw: &str) -> &'static str {
        let r = raw.trim().to_lowercase();
        if r.contains("latino")
            || r.contains("latam")
            || r.contains("américa latina")
            || r.contains("america latina")
            || r.contains("es-419")
            || r.contains("es-mx")
            || r.contains("es-la")
            || r.contains("es_lat")
        {
            "es-lat"
        } else if r.contains("españa") || r.contains("espana") || r.contains("castellano") || r.contains("es-es") {
            "es-es"
        } else if r.starts_with("es") || r.starts_with("spa") || r.starts_with("esp") || r.contains("español") || r.contains("spanish") {
            "es"
        } else if r.starts_with("pt") || r.starts_with("por") || r.contains("portugu") || r.contains("brasil") || r.contains("brazil") {
            "pt"
        } else if r.starts_with("en") || r.starts_with("eng") || r.contains("english") || r.contains("ingl") {
            "en"
        } else {
            "other"
        }
    }

    fn preferred_audio_track(audio_str: &str, pref: &str, fallback: usize) -> usize {
        let parts: Vec<&str> = audio_str.split(&[',', '/'][..]).collect();
        let target = if pref.trim().is_empty() { "es-lat" } else { pref.trim() };
        for (i, p) in parts.iter().enumerate() {
            if Self::audio_preference_kind(p) == target {
                return i;
            }
        }
        if target == "es-lat" {
            for cand in ["es", "en", "es-es"] {
                for (i, p) in parts.iter().enumerate() {
                    if Self::audio_preference_kind(p) == cand {
                        return i;
                    }
                }
            }
        }
        if fallback < parts.len() {
            fallback
        } else {
            0
        }
    }

    async fn attach_subtitles(&self, val: &mut Value) {
        if let Some(subs) = val.get("subtitles").and_then(|v| v.as_array()).cloned() {
            let mut out = Vec::with_capacity(subs.len());
            for sub in subs {
                let lang = sub.get("lang").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let format = sub.get("format").and_then(|v| v.as_str()).unwrap_or("srt").to_string();
                let url = sub.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let proxied = if url.is_empty() {
                    String::new()
                } else {
                    self.proxy.add_subtitle(url).await
                };
                out.push(json!({
                    "lang": lang,
                    "format": format,
                    "url": proxied
                }));
            }
            if let Some(obj) = val.as_object_mut() {
                obj.insert("subtitles".into(), Value::Array(out));
            }
        }
    }

    pub async fn handle_ping(&self) -> Value {
        let sess = self.portal.seeds.session.read().await.clone();
        let seeds = self.portal.seeds.seed_status().await;
        let relay_avail = self.relay.available().await;
        let relay_path = self.relay.path_str().await;
        let relay_state = self.relay.state().await;
        let proxy_stats = self.proxy.stats().await;
        let up = self.upstream_proxy.read().await.clone();

        json!({
            "returnValue": true,
            "service": "com.webosflux.xuptertv.fidelity.service",
            "version": env!("CARGO_PKG_VERSION"),
            "runtime": "rust-tauri-v2",
            "platform": format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
            "uptime": now_ms().saturating_sub(self.start_ms) / 1000,
            "loadErrors": {},
            "portalHosts": "magis",
            "proxyPort": self.proxy.port(),
            "relayAvailable": relay_avail,
            "ffmpegPath": relay_path,
            "relayState": relay_state,
            "relayPort": self.relay.port(),
            "upstreamProxy": up,
            "seeds": seeds,
            "session": {
                "ready": sess.ready,
                "usingSeed": sess.uses_seed,
                "userId": if sess.user_id.is_empty() { "" } else { "ok" },
                "token": if sess.user_token.is_empty() { "" } else { "ok" },
                "lastError": sess.last_error
            },
            "devMode": { "available": false },
            "proxyStats": proxy_stats
        })
    }

    pub async fn handle_home(&self, params: &Value) -> Value {
        let root_raw = Self::param_str(params, "root");
        let root = if root_raw.is_empty() { "movies" } else { root_raw.as_str() };
        let page = Self::param_u32(params, "pageNum", 1);
        match self.portal.home(root, page).await {
            Ok(v) => Self::ok_json(v),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_search(&self, params: &Value) -> Value {
        let q = Self::param_str(params, "value");
        let page = Self::param_u32(params, "pageNum", 1);
        match self.portal.search(&q, page).await {
            Ok(v) => Self::ok_json(v),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_detail(&self, params: &Value) -> Value {
        let cid = Self::param_str(params, "contentId");
        match self.portal.detail(&cid).await {
            Ok(v) => Self::ok_json(v),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_media_info(&self, params: &Value) -> Value {
        let cid = Self::param_str(params, "contentId");
        let sid = Self::param_str(params, "seriesContentId");
        match self.portal.media_info(&cid, &sid).await {
            Ok(mut v) => {
                self.attach_subtitles(&mut v).await;
                Self::ok_json(v)
            }
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_resolve(&self, params: &Value, force_smooth: bool) -> Value {
        let cid = Self::param_str(params, "contentId");
        let sid = Self::param_str(params, "seriesContentId");
        let track_idx = Self::param_usize_opt(params, "trackIndex");

        let mut res = match self.portal.resolve_vod(&cid, &sid, track_idx).await {
            Ok(v) => v,
            Err(e) => return Self::err_json(&e),
        };

        let raw_url = res.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let codec = res.get("codec").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
        let mime = res.get("mime").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
        let duration = res.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let headers = Self::parse_headers(res.get("headers"));
        let backups = Self::parse_backups(res.get("backupUrls"));

        let is_hevc = codec.contains("hevc") || codec.contains("h265") || codec.contains("h.265") || mime.contains("hevc");
        let is_m3u8 = raw_url.to_ascii_lowercase().contains(".m3u8") || mime.contains("mpegurl");
        let is_ts = !is_m3u8 && (mime == "video/mp2t" || raw_url.to_ascii_lowercase().ends_with(".ts"));

        let pb_mode = Self::param_str(params, "playbackMode");
        let explicit_relay = force_smooth
            || Self::param_bool(params, "forceRelay")
            || pb_mode == "smooth"
            || pb_mode == "relay";

        let relay_avail = self.relay.available().await;
        if explicit_relay && !relay_avail {
            return Self::err_json("Modo Fluido no disponible: ffmpeg no es ejecutable en este equipo");
        }

        // En Windows WebView2 (Chromium), los flujos MPEG-TS o HEVC pasan por FFmpeg relay cuando está disponible
        let use_relay = explicit_relay || (relay_avail && (is_ts || is_hevc));

        let host = url::Url::parse(&raw_url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .unwrap_or_default();
        let ip = if !host.is_empty() && !is_ipv4(&host) {
            self.portal.dns.resolve_ip(&host, true).await.unwrap_or_default()
        } else {
            String::new()
        };

        let ext = if is_m3u8 {
            "m3u8"
        } else if mime == "video/mp4" {
            "mp4"
        } else {
            "ts"
        };

        let token = self
            .proxy
            .add_stream(&raw_url, headers.clone(), duration, &ip, backups, false, false)
            .await;
        let proxy_url = format!("{}/media/{}/stream.{}", self.proxy.base_url(), token, ext);

        if use_relay {
            let audio_str = res.get("audio").and_then(|v| v.as_str()).unwrap_or("");
            let audio_pref = Self::param_str(params, "audioPreference");
            let audio_fallback = Self::param_u32(params, "audioTrack", 0) as usize;
            let audio_idx = Self::preferred_audio_track(audio_str, &audio_pref, audio_fallback);
            let cont_raw = Self::param_str(params, "container");
            let cont = if cont_raw == "ts" { "ts" } else { "mp4" };

            let relay_url = self
                .relay
                .register(&raw_url, headers, &proxy_url, audio_idx, is_hevc, cont)
                .await;

            if let Some(obj) = res.as_object_mut() {
                obj.insert("proxyPath".into(), json!(relay_url));
                obj.insert("mime".into(), json!(if cont == "ts" { "video/mp2t" } else { "video/mp4" }));
                obj.insert("container".into(), json!(cont));
                obj.insert("isRelay".into(), json!(true));
                obj.insert("isHls".into(), json!(false));
            }
        } else if let Some(obj) = res.as_object_mut() {
            obj.insert("proxyPath".into(), json!(proxy_url));
            obj.insert("isHls".into(), json!(is_m3u8));
            if is_m3u8 && mime.is_empty() {
                obj.insert("mime".into(), json!("application/x-mpegurl"));
            }
        }

        self.attach_subtitles(&mut res).await;
        Self::ok_json(res)
    }

    pub async fn handle_live_categories(&self) -> Value {
        match self.portal.get_live_categories().await {
            Ok(cats) => json!({ "returnValue": true, "categories": cats }),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_live_channels(&self, params: &Value) -> Value {
        let col_id = params.get("columnId").cloned().filter(|v| !v.is_null());
        let page = Self::param_u32(params, "pageNum", 1);
        let size = Self::param_u32(params, "pageSize", 200);
        match self.portal.get_live_channels(col_id, page, size).await {
            Ok((channels, page_out, has_more)) => json!({
                "returnValue": true,
                "channels": channels,
                "pageNum": page_out,
                "hasMore": has_more
            }),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_resolve_live(&self, params: &Value) -> Value {
        let s_url = Self::param_str(params, "streamUrl");
        let c_code = Self::param_str(params, "channelCode");
        let ch_name = Self::param_str(params, "name");
        let force = Self::param_bool(params, "force");

        let tv_code = if let Some(rest) = s_url.strip_prefix("tvplus:").or_else(|| s_url.strip_prefix("TVPLUS:")) {
            Some(rest.to_string())
        } else if let Some(rest) = c_code.strip_prefix("tvplus:").or_else(|| c_code.strip_prefix("TVPLUS:")) {
            Some(rest.to_string())
        } else {
            None
        };

        if let Some(code) = tv_code {
            match self.portal.tvplus.resolve(&self.portal.dns, &code, force).await {
                Ok(tv_res) => {
                    let url = tv_res.url;
                    let headers = tv_res.headers;
                    let is_hls = tv_res.is_hls;
                    let host = url::Url::parse(&url)
                        .ok()
                        .and_then(|u| u.host_str().map(|s| s.to_string()))
                        .unwrap_or_default();
                    let ip = if !host.is_empty() && !is_ipv4(&host) {
                        self.portal.dns.resolve_ip(&host, true).await.unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let is_247 = ch_name.to_lowercase().contains("24/7")
                        || ch_name.to_lowercase().contains("24-7")
                        || ch_name.to_lowercase().contains("24 7");
                    let tok = self
                        .proxy
                        .add_stream(&url, headers, 0.0, &ip, vec![], is_hls, is_247)
                        .await;
                    return json!({
                        "returnValue": true,
                        "url": url,
                        "proxyPath": format!("{}/media/{}/stream.m3u8", self.proxy.base_url(), tok),
                        "isHls": is_hls
                    });
                }
                Err(err) => {
                    if c_code.is_empty() || c_code.to_lowercase().starts_with("tvplus:") {
                        return Self::err_json(&err);
                    }
                }
            }
        }

        if !s_url.is_empty() {
            let host = url::Url::parse(&s_url)
                .ok()
                .and_then(|u| u.host_str().map(|s| s.to_string()))
                .unwrap_or_default();
            let ip = if !host.is_empty() && !is_ipv4(&host) {
                self.portal.dns.resolve_ip(&host, true).await.unwrap_or_default()
            } else {
                String::new()
            };
            let is_247 = ch_name.to_lowercase().contains("24/7")
                || ch_name.to_lowercase().contains("24-7")
                || ch_name.to_lowercase().contains("24 7");
            let tok = self
                .proxy
                .add_stream(&s_url, HashMap::new(), 0.0, &ip, vec![], true, is_247)
                .await;
            return json!({
                "returnValue": true,
                "url": s_url,
                "proxyPath": format!("{}/media/{}/stream.m3u8", self.proxy.base_url(), tok),
                "isHls": true
            });
        }

        if c_code.is_empty() {
            return Self::err_json("channelCode requerido");
        }

        match self.portal.resolve_live_portal(&c_code, force).await {
            Ok(mut res) => {
                let raw_url = res.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let headers = Self::parse_headers(res.get("headers"));
                let backups = Self::parse_backups(res.get("backupUrls"));
                let resolved_name = res.get("name").and_then(|v| v.as_str()).unwrap_or(&ch_name).to_string();
                let is_247 = resolved_name.to_lowercase().contains("24/7")
                    || resolved_name.to_lowercase().contains("24-7")
                    || resolved_name.to_lowercase().contains("24 7");

                let host = url::Url::parse(&raw_url)
                    .ok()
                    .and_then(|u| u.host_str().map(|s| s.to_string()))
                    .unwrap_or_default();
                let ip = if !host.is_empty() && !is_ipv4(&host) {
                    self.portal.dns.resolve_ip(&host, true).await.unwrap_or_default()
                } else {
                    String::new()
                };
                let tok = self
                    .proxy
                    .add_stream(&raw_url, headers, 0.0, &ip, backups, true, is_247)
                    .await;
                if let Some(obj) = res.as_object_mut() {
                    obj.insert(
                        "proxyPath".into(),
                        json!(format!("{}/media/{}/stream.m3u8", self.proxy.base_url(), tok)),
                    );
                    obj.insert("isHls".into(), json!(true));
                }
                Self::ok_json(res)
            }
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_fetch_m3u(&self, params: &Value) -> Value {
        let u = Self::param_str(params, "url");
        if u.is_empty() {
            return Self::err_json("url requerida");
        }
        match self.portal.fetch_m3u(&u).await {
            Ok(channels) => json!({ "returnValue": true, "channels": channels }),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_prewarm(&self, params: &Value) -> Value {
        if Self::param_bool(params, "force") {
            let mut w = self.portal.seeds.session.write().await;
            w.ready = false;
            w.user_id.clear();
            w.user_token.clear();
            w.sn_token.clear();
            w.seed = None;
            w.uses_seed = false;
            w.at = 0;
            w.last_error.clear();
        }
        match self.portal.ensure_session().await {
            Ok(()) => {
                let s = self.portal.seeds.session.read().await;
                json!({
                    "returnValue": true,
                    "sn": s.sn,
                    "userId": s.user_id,
                    "usingSeed": s.uses_seed,
                    "lastError": s.last_error
                })
            }
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_netdiag(&self, params: &Value) -> Value {
        let mut diag = self.portal.diagnostics().await;
        let relay_st = self.relay.state().await;
        let proxy_st = self.proxy.stats().await;
        let log_ring = self.live_log.read().await;
        let start = log_ring.len().saturating_sub(24);
        let tail: Vec<Value> = log_ring[start..].to_vec();

        if let Some(obj) = diag.as_object_mut() {
            obj.insert("returnValue".into(), json!(true));
            obj.insert("relay".into(), relay_st);
            obj.insert("liveLog".into(), Value::Array(tail));
            obj.insert("proxyStats".into(), proxy_st);
            obj.insert(
                "codec".into(),
                json!({
                    "h264": Self::param_str(params, "codecH264"),
                    "hevc": Self::param_str(params, "codecHEVC"),
                    "hls": Self::param_str(params, "codecHLS"),
                }),
            );
        }
        diag
    }

    pub async fn handle_abort_media(&self, params: &Value) -> Value {
        self.relay.stop_current().await;
        self.proxy.kill_active_streams();
        let ch = Self::param_str(params, "channelCode");
        if Self::param_bool(params, "invalidate") || !ch.is_empty() {
            self.portal.invalidate_live_channel(&ch).await;
        }
        json!({ "returnValue": true })
    }

    pub async fn handle_invalidate_live(&self, params: &Value) -> Value {
        let ch = Self::param_str(params, "channelCode");
        self.portal.invalidate_live_channel(&ch).await;
        json!({ "returnValue": true })
    }

    pub async fn handle_check_update(&self, params: &Value) -> Value {
        let force = Self::param_bool(params, "force");
        match self.updater.check_for_updates(force).await {
            Ok(res) => AppUpdater::to_check_json(&res),
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_install_update(&self) -> Value {
        match self.updater.download_and_prepare().await {
            Ok((installer_path, temp_dir, check)) => {
                self.relay.stop_current().await;
                self.proxy.kill_active_streams();
                let cur_exe = std::env::current_exe().ok();
                if let Err(e) = AppUpdater::spawn_windows_installer(&installer_path, &temp_dir, cur_exe) {
                    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                    return Self::err_json(&e);
                }
                if let Some(handle) = self.app_handle.clone() {
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                        handle.exit(0);
                    });
                }
                json!({
                    "returnValue": true,
                    "installing": true,
                    "version": check.latest_version
                })
            }
            Err(e) => Self::err_json(&e),
        }
    }

    pub async fn handle_set_session(&self, params: &Value) -> Value {
        let action = Self::param_str(params, "action");
        if action == "reset" || Self::param_bool(params, "reset") {
            return match self.portal.reset_identity().await {
                Ok(v) => json!({ "returnValue": true, "ok": true, "reset": true, "identity": v }),
                Err(e) => Self::err_json(&e),
            };
        }
        if action == "shared" || Self::param_bool(params, "useShared") {
            return match self.portal.login_shared_account().await {
                Ok(()) => {
                    let sess = self.portal.seeds.session.read().await.clone();
                    json!({ "returnValue": true, "ok": true, "shared": true, "session": sess })
                }
                Err(e) => Self::err_json(&e),
            };
        }
        let uid = Self::param_str(params, "userId").trim().to_string();
        let tok = Self::param_str(params, "userToken").trim().to_string();
        let sn = Self::param_str(params, "sn").trim().to_string();
        if uid.is_empty() || tok.is_empty() {
            return Self::err_json("Faltan userId o userToken");
        }
        let ok = self.portal.seeds.set_manual_session(&uid, &tok, &sn).await;
        json!({ "returnValue": true, "ok": ok, "userId": uid })
    }

    pub async fn handle_set_bearer(&self, params: &Value) -> Value {
        let b = Self::param_str(params, "bearer").trim().to_string();
        if b.is_empty() {
            return Self::err_json("Falta bearer");
        }
        self.portal.seeds.set_kino_bearer(&b).await;
        let preview: String = b.chars().take(8).collect();
        json!({ "returnValue": true, "ok": true, "bearer": format!("{}...", preview) })
    }

    pub async fn handle_set_proxy(&self, params: &Value) -> Value {
        let u = Self::param_str(params, "url").trim().to_string();
        *self.upstream_proxy.write().await = if u.is_empty() { None } else { Some(u.clone()) };
        json!({ "returnValue": true, "proxy": if u.is_empty() { Value::Null } else { json!({ "url": u }) } })
    }

    pub async fn handle_live_log(&self, params: &Value) -> Value {
        if let Some(events) = params.get("events").and_then(|v| v.as_array()) {
            let mut ring = self.live_log.write().await;
            for v in events.iter().take(40) {
                ring.push(json!({
                    "at": now_ms(),
                    "ev": Self::param_str(v, "ev").chars().take(24).collect::<String>(),
                    "t": v.get("t").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    "rs": v.get("rs").and_then(|x| x.as_i64()).unwrap_or(0),
                    "err": v.get("err").and_then(|x| x.as_i64()).unwrap_or(0),
                    "buf": v.get("buf").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    "ch": Self::param_str(v, "ch").chars().take(40).collect::<String>()
                }));
            }
            while ring.len() > 60 {
                ring.remove(0);
            }
        }
        let events_out = self.live_log.read().await.clone();
        let proxy_stats = self.proxy.stats().await;
        json!({
            "returnValue": true,
            "events": events_out,
            "proxyStats": proxy_stats
        })
    }
}

fn parse_query_params(qmap: HashMap<String, String>) -> Value {
    let mut obj = serde_json::Map::new();
    if let Some(q_raw) = qmap.get("q") {
        if let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(q_raw) {
            for (k, v) in parsed {
                obj.insert(k, v);
            }
        }
    }
    for (k, v) in qmap {
        if k == "q" {
            continue;
        }
        let val = if v == "true" {
            Value::Bool(true)
        } else if v == "false" {
            Value::Bool(false)
        } else if v == "null" {
            Value::Null
        } else if (v.starts_with('{') && v.ends_with('}')) || (v.starts_with('[') && v.ends_with(']')) {
            serde_json::from_str(&v).unwrap_or(Value::String(v))
        } else {
            Value::String(v)
        };
        obj.insert(k, val);
    }
    Value::Object(obj)
}

fn merge_body_params(mut qval: Value, body: Option<Value>) -> Value {
    if let (Some(qobj), Some(Value::Object(bobj))) = (qval.as_object_mut(), body) {
        for (k, v) in bobj {
            qobj.insert(k, v);
        }
    }
    qval
}

fn json_resp(val: Value) -> Response {
    (
        StatusCode::OK,
        [("cache-control", "no-store")],
        Json(val),
    )
        .into_response()
}

fn build_http_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let api_routes = Router::new()
        .route("/ping", get(|State(s): State<AppState>| async move { json_resp(s.handle_ping().await) }))
        .route(
            "/heartbeat",
            get(|State(s): State<AppState>| async move {
                json_resp(json!({
                    "returnValue": true,
                    "alive": true,
                    "proxyPort": s.proxy.port(),
                    "timestamp": now_ms()
                }))
            }),
        )
        .route(
            "/keepAlive",
            get(|| async { json_resp(json!({ "returnValue": true, "subscribed": false })) }),
        )
        .route(
            "/home",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_home(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_home(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/search",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_search(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_search(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/detail",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_detail(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_detail(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/mediaInfo",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_media_info(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/resolve",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_resolve(&parse_query_params(q), false).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_resolve(&merge_body_params(parse_query_params(q), Some(b)), false).await)
            }),
        )
        .route(
            "/resolveSmooth",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_resolve(&parse_query_params(q), true).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_resolve(&merge_body_params(parse_query_params(q), Some(b)), true).await)
            }),
        )
        .route(
            "/liveCategories",
            get(|State(s): State<AppState>| async move { json_resp(s.handle_live_categories().await) }),
        )
        .route(
            "/liveChannels",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_live_channels(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/resolveLive",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_resolve_live(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_resolve_live(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/fetchM3u",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_fetch_m3u(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/abortMedia",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_abort_media(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_abort_media(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/invalidateLive",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_invalidate_live(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_invalidate_live(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/prewarm",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_prewarm(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/netdiag",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_netdiag(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/setSession",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_set_session(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/setBearer",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_set_bearer(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/setProxy",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_set_proxy(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/liveLog",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_live_log(&parse_query_params(q)).await)
            })
            .post(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>, Json(b): Json<Value>| async move {
                json_resp(s.handle_live_log(&merge_body_params(parse_query_params(q), Some(b))).await)
            }),
        )
        .route(
            "/checkUpdate",
            get(|Query(q): Query<HashMap<String, String>>, State(s): State<AppState>| async move {
                json_resp(s.handle_check_update(&parse_query_params(q)).await)
            }),
        )
        .route(
            "/installUpdate",
            post(|State(s): State<AppState>| async move {
                json_resp(s.handle_install_update().await)
            })
            .get(|State(s): State<AppState>| async move {
                json_resp(s.handle_install_update().await)
            }),
        )
        .route(
            "/updateStatus",
            get(|State(s): State<AppState>| async move {
                let st = s.updater.status().await;
                json_resp(json!({
                    "returnValue": true,
                    "status": st
                }))
            }),
        )
        .route(
            "/devModeStatus",
            get(|| async { json_resp(json!({ "returnValue": true, "available": false })) }),
        )
        .with_state(state.clone());

    Router::new()
        .merge(api_routes)
        .merge(media_routes(state.proxy))
        .merge(relay_routes(state.relay))
        .layer(cors)
}

#[tauri::command]
async fn init_session(state: tauri::State<'_, AppState>) -> Result<Value, String> {
    Ok(state.handle_prewarm(&json!({})).await)
}

#[tauri::command]
async fn get_home(
    state: tauri::State<'_, AppState>,
    root: String,
    page: Option<u32>,
) -> Result<Value, String> {
    Ok(state
        .handle_home(&json!({ "root": root, "pageNum": page.unwrap_or(1) }))
        .await)
}

#[tauri::command]
async fn search_catalog(
    state: tauri::State<'_, AppState>,
    query: String,
    page: Option<u32>,
) -> Result<Value, String> {
    Ok(state
        .handle_search(&json!({ "value": query, "pageNum": page.unwrap_or(1) }))
        .await)
}

#[tauri::command]
async fn get_detail(
    state: tauri::State<'_, AppState>,
    content_id: String,
) -> Result<Value, String> {
    Ok(state.handle_detail(&json!({ "contentId": content_id })).await)
}

#[tauri::command]
async fn resolve_vod(
    state: tauri::State<'_, AppState>,
    content_id: String,
    series_id: Option<String>,
    track_index: Option<usize>,
) -> Result<Value, String> {
    Ok(state
        .handle_resolve(
            &json!({
                "contentId": content_id,
                "seriesContentId": series_id.unwrap_or_default(),
                "trackIndex": track_index
            }),
            false,
        )
        .await)
}

#[tauri::command]
async fn resolve_smooth(
    state: tauri::State<'_, AppState>,
    content_id: String,
    series_id: Option<String>,
    track_index: Option<usize>,
) -> Result<Value, String> {
    Ok(state
        .handle_resolve(
            &json!({
                "contentId": content_id,
                "seriesContentId": series_id.unwrap_or_default(),
                "trackIndex": track_index
            }),
            true,
        )
        .await)
}

#[tauri::command]
async fn media_info(
    state: tauri::State<'_, AppState>,
    content_id: String,
    series_id: Option<String>,
) -> Result<Value, String> {
    Ok(state
        .handle_media_info(&json!({
            "contentId": content_id,
            "seriesContentId": series_id.unwrap_or_default()
        }))
        .await)
}

#[tauri::command]
async fn get_live_categories(state: tauri::State<'_, AppState>) -> Result<Value, String> {
    Ok(state.handle_live_categories().await)
}

#[tauri::command]
async fn get_live_channels(
    state: tauri::State<'_, AppState>,
    column_id: Option<Value>,
    page: Option<u32>,
    page_size: Option<u32>,
) -> Result<Value, String> {
    Ok(state
        .handle_live_channels(&json!({
            "columnId": column_id,
            "pageNum": page.unwrap_or(1),
            "pageSize": page_size.unwrap_or(200)
        }))
        .await)
}

#[tauri::command]
async fn resolve_live(
    state: tauri::State<'_, AppState>,
    channel_code: Option<String>,
    stream_url: Option<String>,
    name: Option<String>,
    force: Option<bool>,
) -> Result<Value, String> {
    Ok(state
        .handle_resolve_live(&json!({
            "channelCode": channel_code.unwrap_or_default(),
            "streamUrl": stream_url.unwrap_or_default(),
            "name": name.unwrap_or_default(),
            "force": force.unwrap_or(false)
        }))
        .await)
}

#[tauri::command]
async fn fetch_m3u(state: tauri::State<'_, AppState>, url: String) -> Result<Value, String> {
    Ok(state.handle_fetch_m3u(&json!({ "url": url })).await)
}

#[tauri::command]
async fn stop_playback(
    state: tauri::State<'_, AppState>,
    channel_code: Option<String>,
    invalidate: Option<bool>,
) -> Result<Value, String> {
    Ok(state
        .handle_abort_media(&json!({
            "channelCode": channel_code.unwrap_or_default(),
            "invalidate": invalidate.unwrap_or(false)
        }))
        .await)
}

#[tauri::command]
async fn invalidate_live(
    state: tauri::State<'_, AppState>,
    channel_code: Option<String>,
) -> Result<Value, String> {
    Ok(state
        .handle_invalidate_live(&json!({
            "channelCode": channel_code.unwrap_or_default()
        }))
        .await)
}

#[tauri::command]
async fn check_update(state: tauri::State<'_, AppState>, force: Option<bool>) -> Result<Value, String> {
    Ok(state
        .handle_check_update(&json!({ "force": force.unwrap_or(false) }))
        .await)
}

#[tauri::command]
async fn install_update(state: tauri::State<'_, AppState>) -> Result<Value, String> {
    Ok(state.handle_install_update().await)
}

#[tauri::command]
async fn get_update_status(state: tauri::State<'_, AppState>) -> Result<Value, String> {
    let st = state.updater.status().await;
    Ok(json!({ "returnValue": true, "status": st }))
}

#[tauri::command]
async fn get_diagnostics(state: tauri::State<'_, AppState>) -> Result<Value, String> {
    Ok(state.handle_netdiag(&json!({})).await)
}

#[tauri::command]
fn get_bridge_url(state: tauri::State<'_, AppState>) -> String {
    format!("http://127.0.0.1:{}", state.local_port)
}

pub fn run() {
    let app = tauri::Builder::default()
        .setup(|app| {
            let data_dir: PathBuf = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("hydra-launcher"));

            let dns = DnsDoh::new();
            let seeds = SeedManager::new(data_dir);
            let portal = PortalApi::new(dns.clone(), seeds);
            let proxy = MediaProxy::new(dns.clone());
            let relay = FfmpegRelay::new(dns.clone());
            let updater = AppUpdater::new();
            let app_handle = app.handle().clone();

            let (api_port, relay_port) = tauri::async_runtime::block_on(async {
                relay.probe_executable().await;

                let api_listener = TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("No se pudo abrir puerto local para el servicio");
                let api_port = api_listener.local_addr().unwrap().port();
                proxy.set_port(api_port);

                let relay_listener = TcpListener::bind("127.0.0.1:8787").await.ok();
                let relay_port = match &relay_listener {
                    Some(l) => l.local_addr().unwrap().port(),
                    None => api_port,
                };
                relay.set_port(relay_port).await;

                let state_for_http = AppState {
                    portal: portal.clone(),
                    proxy: proxy.clone(),
                    relay: relay.clone(),
                    updater: updater.clone(),
                    app_handle: Some(app_handle.clone()),
                    local_port: api_port,
                    start_ms: now_ms(),
                    live_log: Arc::new(RwLock::new(Vec::new())),
                    upstream_proxy: Arc::new(RwLock::new(None)),
                };

                let router = build_http_router(state_for_http);
                tauri::async_runtime::spawn(async move {
                    let _ = axum::serve(api_listener, router).await;
                });

                if let Some(rl) = relay_listener {
                    let relay_app = relay_routes(relay.clone()).layer(
                        CorsLayer::new()
                            .allow_origin(Any)
                            .allow_methods(Any)
                            .allow_headers(Any),
                    );
                    tauri::async_runtime::spawn(async move {
                        let _ = axum::serve(rl, relay_app).await;
                    });
                }

                (api_port, relay_port)
            });

            let app_state = AppState {
                portal: portal.clone(),
                proxy,
                relay: relay.clone(),
                updater,
                app_handle: Some(app_handle),
                local_port: api_port,
                start_ms: now_ms(),
                live_log: Arc::new(RwLock::new(Vec::new())),
                upstream_proxy: Arc::new(RwLock::new(None)),
            };
            app.manage(app_state);

            // Pre-calentar sesión y catálogo en segundo plano
            tauri::async_runtime::spawn(async move {
                let _ = portal.ensure_session().await;
            });

            let bridge_url = format!("http://127.0.0.1:{}", api_port);
            let init_js = format!(
                r#"
                (function() {{
                    var svc = "{bridge}";
                    try {{
                        window.XUPERTV_API = Object.assign(window.XUPERTV_API || {{}}, {{
                            devServiceUrl: svc,
                            nativeRuntime: "tauri-rust",
                            relayPort: {relay_port}
                        }});
                        if (!/[?&]service=/.test(window.location.search || "")) {{
                            var sep = window.location.search ? "&" : "?";
                            window.history.replaceState(null, "", window.location.pathname + window.location.search + sep + "service=" + encodeURIComponent(svc) + window.location.hash);
                        }}
                    }} catch (e) {{}}
                }})();
                "#,
                bridge = bridge_url,
                relay_port = relay_port
            );

            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Hydra Port Windows")
                .inner_size(1280.0, 720.0)
                .min_inner_size(960.0, 540.0)
                .center()
                .resizable(true)
                .initialization_script(&init_js)
                .build()?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            init_session,
            get_home,
            search_catalog,
            get_detail,
            resolve_vod,
            resolve_smooth,
            media_info,
            get_live_categories,
            get_live_channels,
            resolve_live,
            fetch_m3u,
            stop_playback,
            invalidate_live,
            check_update,
            install_update,
            get_update_status,
            get_diagnostics,
            get_bridge_url
        ])
        .build(tauri::generate_context!())
        .expect("Error construyendo aplicación Tauri Hydra Port Windows");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            let state = app_handle.state::<AppState>().inner().clone();
            tauri::async_runtime::block_on(async move {
                state.relay.stop_current().await;
                state.proxy.kill_active_streams();
            });
        }
    });
}
