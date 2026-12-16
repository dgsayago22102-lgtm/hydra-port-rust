use crate::dns_doh::{is_ipv4, now_ms, DnsDoh};
use crate::moviezone::MovieZoneClient;
use crate::portal_crypto::{
    build_portal_headers, decrypt_blob, encrypt_body, md5_hex, root_code_for, sign_o3, APK_VERSION,
    APP_ID, DEFAULT_HOSTS, FIXED_DRM_ID, FIXED_MAC, FIXED_RESERVE1, PORTAL_CODE, SNTOKEN_SALT,
    SPKG_VER, UA_CDN,
};
use crate::seeds::{
    is_session_dead_code, SeedManager, SESSION_MAX_AGE_MS, SHARED_EMAIL, SHARED_PASSWORD_RAW,
    SHARED_PASSWORD_SALT,
};
use crate::tvplus::TvPlusClient;
use rand::RngCore;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

const TREE_TTL_MS: u64 = 600_000;
const SEARCH_TTL_MS: u64 = 180_000;
const SLB_TTL_MS: u64 = 300_000;
const PLAY_TTL_MS: u64 = 60_000;
const LIVE_RESOLVE_CACHE_MS: u64 = 120_000;
const SEED_RESCUE_ROUNDS: usize = 8;

#[derive(Clone)]
pub struct PortalApi {
    pub dns: DnsDoh,
    pub seeds: SeedManager,
    pub tvplus: TvPlusClient,
    pub moviezone: MovieZoneClient,
    hosts: Arc<RwLock<Vec<String>>>,
    preferred_host: Arc<RwLock<String>>,
    rate_lock: Arc<Mutex<u64>>,
    session_lock: Arc<Mutex<()>>,
    tree_cache: Arc<RwLock<HashMap<String, (u64, Value)>>>,
    search_cache: Arc<RwLock<HashMap<String, (u64, Value)>>>,
    item_cache: Arc<RwLock<HashMap<String, Value>>>,
    slb_cache: Arc<RwLock<Option<(u64, Value)>>>,
    play_cache: Arc<RwLock<HashMap<String, (u64, Value)>>>,
    live_categories_cache: Arc<RwLock<Option<Vec<Value>>>>,
    live_channel_cache: Arc<RwLock<HashMap<String, Value>>>,
    live_resolve_cache: Arc<RwLock<HashMap<String, (u64, Value)>>>,
}

#[derive(Debug)]
struct PortalError {
    message: String,
    portal_code: Option<String>,
}

impl std::fmt::Display for PortalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl PortalApi {
    pub fn new(dns: DnsDoh, seeds: SeedManager) -> Self {
        Self {
            dns,
            seeds,
            tvplus: TvPlusClient::new(),
            moviezone: MovieZoneClient::new(),
            hosts: Arc::new(RwLock::new(
                DEFAULT_HOSTS.iter().map(|s| (*s).to_string()).collect(),
            )),
            preferred_host: Arc::new(RwLock::new(String::new())),
            rate_lock: Arc::new(Mutex::new(0)),
            session_lock: Arc::new(Mutex::new(())),
            tree_cache: Arc::new(RwLock::new(HashMap::new())),
            search_cache: Arc::new(RwLock::new(HashMap::new())),
            item_cache: Arc::new(RwLock::new(HashMap::new())),
            slb_cache: Arc::new(RwLock::new(None)),
            play_cache: Arc::new(RwLock::new(HashMap::new())),
            live_categories_cache: Arc::new(RwLock::new(None)),
            live_channel_cache: Arc::new(RwLock::new(HashMap::new())),
            live_resolve_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn random_hex(bytes_len: usize) -> String {
        let mut buf = vec![0u8; bytes_len];
        rand::thread_rng().fill_bytes(&mut buf);
        hex::encode(buf)
    }

    fn device_dict(sn: &str) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("loginType".into(), json!("2"));
        m.insert("appLanguage".into(), json!("en"));
        m.insert("hardwareInfo".into(), json!("ranchu"));
        m.insert("model".into(), json!("sdk_gphone64_arm64"));
        m.insert("product".into(), json!("sdk_gphone64_arm64"));
        m.insert("cpu".into(), json!("arm64-v8a"));
        m.insert("B29".into(), json!(""));
        m.insert("reserve1".into(), json!(FIXED_RESERVE1));
        m.insert("deviceToken".into(), json!(""));
        m.insert("drmId".into(), json!(FIXED_DRM_ID));
        m.insert("sdkVer".into(), json!(33));
        m.insert("apkVersion".into(), json!(APK_VERSION));
        m.insert("sysVersion".into(), json!(SPKG_VER));
        m.insert("appId".into(), json!(APP_ID));
        m.insert("sn".into(), json!(sn));
        m
    }

    async fn host_order(&self) -> Vec<String> {
        let pref = self.preferred_host.read().await.clone();
        let hosts = self.hosts.read().await.clone();
        let mut out = Vec::new();
        if !pref.is_empty() {
            out.push(pref.clone());
        }
        for h in hosts {
            if h != pref {
                out.push(h);
            }
        }
        out
    }

    async fn promote_host(&self, host: &str) {
        *self.preferred_host.write().await = host.to_string();
        let mut hosts = self.hosts.write().await;
        if let Some(pos) = hosts.iter().position(|h| h == host) {
            if pos > 0 {
                let item = hosts.remove(pos);
                hosts.insert(0, item);
            }
        }
    }

    async fn demote_host(&self, host: &str) {
        let mut pref = self.preferred_host.write().await;
        if *pref == host {
            pref.clear();
        }
        drop(pref);
        let mut hosts = self.hosts.write().await;
        if hosts.len() > 1 {
            if let Some(pos) = hosts.iter().position(|h| h == host) {
                let item = hosts.remove(pos);
                hosts.push(item);
            }
        }
    }

    async fn post_raw(&self, endpoint: &str, body_val: &Value) -> Result<Value, PortalError> {
        let json_str = serde_json::to_string(body_val).map_err(|e| PortalError {
            message: format!("{}: error serializando: {}", endpoint, e),
            portal_code: None,
        })?;
        let encrypted = encrypt_body(&json_str).map_err(|e| PortalError {
            message: format!("{}: {}", endpoint, e),
            portal_code: None,
        })?;

        let order = self.host_order().await;
        let mut last_err = PortalError {
            message: format!("{}: el portal no respondio", endpoint),
            portal_code: None,
        };

        for host in order {
            let ip = match self.dns.resolve_ip(&host, true).await {
                Ok(ip) => ip,
                Err(e) => {
                    last_err = PortalError {
                        message: e,
                        portal_code: None,
                    };
                    continue;
                }
            };

            for scheme in ["https", "http"] {
                let port = if scheme == "https" { 443 } else { 80 };
                let Ok(client) = self.dns.build_pinned_client(&host, &ip, port, 3500, true).await else {
                    continue;
                };
                let url = format!("{}://{}/api/portalCore/{}", scheme, host, endpoint);
                let headers = build_portal_headers(&host);
                let resp = client
                    .post(&url)
                    .headers(headers)
                    .body(encrypted.clone())
                    .send()
                    .await;

                let resp = match resp {
                    Ok(r) => r,
                    Err(e) => {
                        last_err = PortalError {
                            message: format!("{}: {} en {}", endpoint, e, host),
                            portal_code: None,
                        };
                        continue;
                    }
                };

                let status = resp.status().as_u16();
                let raw_text = match resp.text().await {
                    Ok(t) => t,
                    Err(e) => {
                        last_err = PortalError {
                            message: format!("{}: {}", endpoint, e),
                            portal_code: None,
                        };
                        continue;
                    }
                };

                let parsed: Value = match serde_json::from_str(&raw_text) {
                    Ok(v) => v,
                    Err(_) => {
                        last_err = PortalError {
                            message: format!("{}: respuesta no JSON ({}) en {}", endpoint, status, host),
                            portal_code: None,
                        };
                        continue;
                    }
                };

                self.promote_host(&host).await;

                let rc = parsed
                    .get("returnCode")
                    .and_then(|v| {
                        if v.is_null() {
                            None
                        } else if let Some(s) = v.as_str() {
                            Some(s.to_string())
                        } else {
                            Some(v.to_string())
                        }
                    })
                    .unwrap_or_default();

                if !rc.is_empty() && rc != "0" {
                    let err_msg = parsed
                        .get("errorMessage")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let pe = PortalError {
                        message: format!("{} -> {} {}", endpoint, rc, err_msg),
                        portal_code: Some(rc.clone()),
                    };
                    if rc == "portal100024" || is_session_dead_code(&rc) {
                        return Err(pe);
                    }
                    return Err(pe);
                }

                if let Some(blob) = parsed.get("data").and_then(|v| v.as_str()) {
                    if !blob.is_empty() {
                        let dec = decrypt_blob(blob).map_err(|e| PortalError {
                            message: format!("{}: no se pudo descifrar ({})", endpoint, e),
                            portal_code: None,
                        })?;
                        let dec_json: Value = serde_json::from_str(&dec).map_err(|_| PortalError {
                            message: format!("{}: respuesta descifrada no JSON", endpoint),
                            portal_code: None,
                        })?;
                        return Ok(dec_json);
                    }
                }

                if let Some(d) = parsed.get("data").filter(|v| !v.is_null()) {
                    return Ok(d.clone());
                }
                return Ok(parsed);
            }

            self.demote_host(&host).await;
            self.dns.clear_cache(Some(&host)).await;
        }

        Err(last_err)
    }

    async fn throttled_post(&self, endpoint: &str, body: &Value, urgent: bool) -> Result<Value, PortalError> {
        if !urgent {
            let mut last = self.rate_lock.lock().await;
            let now = now_ms();
            let elapsed = now.saturating_sub(*last);
            if elapsed < 350 {
                tokio::time::sleep(std::time::Duration::from_millis(350 - elapsed)).await;
            }
            *last = now_ms();
        }
        self.post_raw(endpoint, body).await
    }

    async fn post_device_endpoint(
        &self,
        endpoint: &str,
        params: Map<String, Value>,
        urgent: bool,
    ) -> Result<Value, PortalError> {
        let sn = self.seeds.session.read().await.sn.clone();
        let mut body = Self::device_dict(&sn);
        for (k, v) in params {
            body.insert(k, v);
        }
        self.throttled_post(endpoint, &Value::Object(body), urgent).await
    }

    async fn call_portal(
        &self,
        endpoint: &str,
        params: Map<String, Value>,
        base_fields: bool,
        urgent: bool,
    ) -> Result<Value, String> {
        if !base_fields {
            return self
                .post_device_endpoint(endpoint, params, urgent)
                .await
                .map_err(|e| e.message);
        }

        let mut seed_tried = HashSet::new();
        let mut seed_tries = 0usize;
        let mut session_retried = false;
        let mut shared_retried = false;

        loop {
            let sess = self.seeds.session.read().await.clone();
            let mut body = Map::new();
            body.insert("portalCode".into(), json!(PORTAL_CODE));
            body.insert("userId".into(), json!(sess.user_id));
            body.insert("userToken".into(), json!(sess.user_token));
            for (k, v) in Self::device_dict(&sess.sn) {
                body.insert(k, v);
            }
            for (k, v) in &params {
                body.insert(k.clone(), v.clone());
            }

            match self.throttled_post(endpoint, &Value::Object(body), urgent).await {
                Ok(v) => return Ok(v),
                Err(err) => {
                    let code = err.portal_code.as_deref().unwrap_or("");
                    let is_ver_refused =
                        code == "portal200001" || err.message.contains("200001");
                    let is_auth_err = code == "aaa100028"
                        || code == "aaa100027"
                        || is_session_dead_code(code)
                        || err.message.to_lowercase().contains("token")
                        || err.message.to_lowercase().contains("login");

                    if !is_ver_refused && is_auth_err && !session_retried {
                        session_retried = true;
                        if is_session_dead_code(code) && sess.uses_seed {
                            if let Some(s) = &sess.seed {
                                self.seeds.mark_seed_dead(s).await;
                            }
                        }
                        {
                            let mut w = self.seeds.session.write().await;
                            w.ready = false;
                            w.user_id.clear();
                            w.user_token.clear();
                            w.sn_token.clear();
                            w.seed = None;
                            w.uses_seed = false;
                            w.at = 0;
                        }
                        if self.ensure_session().await.is_ok() {
                            continue;
                        }
                    }

                    if (code == "portal100024" || is_ver_refused || is_auth_err)
                        && seed_tries < SEED_RESCUE_ROUNDS
                    {
                        if (is_session_dead_code(code) || is_ver_refused) && sess.uses_seed {
                            if let Some(s) = &sess.seed {
                                self.seeds.mark_seed_dead(s).await;
                            }
                        }
                        if sess.uses_seed {
                            if let Some(s) = &sess.seed {
                                seed_tried.insert(SeedManager::seed_identity(s));
                            }
                        }
                        if self.seeds.rescue_seed(&self.dns, &mut seed_tried).await.is_ok() {
                            seed_tries += 1;
                            session_retried = false;
                            continue;
                        } else if !shared_retried {
                            shared_retried = true;
                            if self.login_shared_account().await.is_ok() {
                                continue;
                            }
                        }
                    }

                    return Err(err.message);
                }
            }
        }
    }

    pub async fn login_shared_account(&self) -> Result<(), String> {
        let pass_hash = md5_hex(format!("{}{}", SHARED_PASSWORD_RAW, SHARED_PASSWORD_SALT).as_bytes());
        let mut bean = Map::new();
        bean.insert("accountType".into(), json!("2"));
        bean.insert("userName".into(), json!(SHARED_EMAIL));
        bean.insert("password".into(), json!(pass_hash));
        bean.insert("type".into(), json!("1"));
        bean.insert("macAddr".into(), json!(FIXED_MAC));
        bean.insert("areaCode".into(), json!(""));
        bean.insert("verificationCode".into(), json!(""));
        bean.insert("verificationToken".into(), json!(""));
        bean.insert("matadata".into(), json!(""));
        bean.insert("signdata".into(), json!(""));
        bean.insert("channel".into(), json!("default"));

        let res = self
            .post_device_endpoint("v8/login", bean, true)
            .await
            .map_err(|e| e.message)?;
        let uid = res.get("userId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let tok = res.get("userToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if uid.is_empty() || tok.is_empty() {
            return Err("login sin credenciales".to_string());
        }
        {
            let mut w = self.seeds.session.write().await;
            w.user_id = uid;
            w.user_token = tok;
            w.jwt_token = res.get("jwtToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let sn = res.get("sn").and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
            if !sn.is_empty() {
                w.sn = sn;
            }
            w.ready = true;
            w.seed = None;
            w.uses_seed = false;
            w.is_shared = true;
            w.at = now_ms();
            w.last_error.clear();
        }
        self.seeds.save_stored_session().await;
        Ok(())
    }

    pub async fn ensure_session(&self) -> Result<(), String> {
        {
            let sess = self.seeds.session.read().await;
            if sess.ready && !sess.user_id.is_empty() && !sess.user_token.is_empty() {
                if sess.at == 0 || now_ms().saturating_sub(sess.at) < SESSION_MAX_AGE_MS {
                    return Ok(());
                }
            }
        }

        let _lock = self.session_lock.lock().await;
        {
            let sess = self.seeds.session.read().await;
            if sess.ready && !sess.user_id.is_empty() && !sess.user_token.is_empty() {
                if sess.at == 0 || now_ms().saturating_sub(sess.at) < SESSION_MAX_AGE_MS {
                    return Ok(());
                }
            }
        }

        let mut last_err = String::new();
        for attempt in 0..2 {
            let mut fp = Map::new();
            fp.insert("board".into(), json!("goldfish_arm64"));
            fp.insert("brand".into(), json!("google"));
            fp.insert("cpuAbi".into(), json!("arm64-v8a"));
            fp.insert("device".into(), json!("emu64a"));
            fp.insert("diskInfo".into(), json!("8GB"));
            fp.insert("display".into(), json!("sdk_gphone64_arm64"));
            fp.insert(
                "fingerprint".into(),
                json!("google/sdk_gphone64_arm64/emu64a:14/UE1A.230829.036/11228894:user/release-keys"),
            );
            fp.insert("hardware".into(), json!("ranchu"));
            fp.insert("host".into(), json!("abfarm"));
            fp.insert("manufacturer".into(), json!("Google"));
            fp.insert("ramSize".into(), json!("4GB"));
            fp.insert("romSize".into(), json!("8GB"));
            fp.insert("tags".into(), json!("release-keys"));
            fp.insert("verId".into(), json!(""));
            fp.insert("androidId".into(), json!(Self::random_hex(8)));
            fp.insert("cpuId".into(), json!(Self::random_hex(8)));
            fp.insert("serialNumber".into(), json!(Self::random_hex(8)));
            fp.insert("etheMac".into(), json!("02:11:22:33:44:55"));
            fp.insert("gatewayMac".into(), json!("02:11:22:33:44:56"));
            fp.insert("wifiMac".into(), json!("02:11:22:33:44:57"));

            match self
                .post_device_endpoint("v3/snToken", fp, true)
                .await
                .map_err(|e| e.message)
            {
                Ok(sn_res) => {
                    let sn_token = sn_res
                        .get("snToken")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if sn_token.is_empty() {
                        last_err = "el portal no devolvio snToken".to_string();
                        break;
                    }
                    let sn = sn_res
                        .get("sn")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| md5_hex(format!("{}{}", sn_token, SNTOKEN_SALT).as_bytes()));

                    {
                        let mut w = self.seeds.session.write().await;
                        w.sn_token = sn_token.clone();
                        w.sn = sn;
                    }

                    let mut act = Map::new();
                    act.insert("snToken".into(), json!(sn_token));
                    act.insert("authVersion".into(), json!(""));
                    act.insert("authCode".into(), json!(""));
                    act.insert("preCode".into(), json!(""));
                    act.insert("macAddr".into(), json!(FIXED_MAC));
                    act.insert("reserve1".into(), json!(""));
                    act.insert("openNum".into(), json!(4));
                    act.insert("channel".into(), json!("default"));
                    act.insert("matadata".into(), json!(""));
                    act.insert("signdata".into(), json!(""));

                    match self
                        .post_device_endpoint("v8/active", act, true)
                        .await
                        .map_err(|e| e.message)
                    {
                        Ok(act_res) => {
                            let uid = act_res.get("userId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let utok = act_res.get("userToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            if utok.is_empty() {
                                last_err = "el portal no activo el dispositivo".to_string();
                                break;
                            }
                            {
                                let mut w = self.seeds.session.write().await;
                                w.user_id = uid;
                                w.user_token = utok;
                                w.ready = true;
                                w.seed = None;
                                w.uses_seed = false;
                                w.is_shared = false;
                                w.at = now_ms();
                                w.last_error.clear();
                            }
                            self.seeds.save_stored_session().await;
                            return Ok(());
                        }
                        Err(e) => {
                            last_err = format!("v8/active: {}", e);
                            if e.contains("portal") {
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    last_err = format!("v3/snToken: {}", e);
                    if e.contains("portal") {
                        break;
                    }
                }
            }
            if attempt == 0 {
                let mut hosts = self.hosts.write().await;
                if hosts.len() > 1 {
                    let first = hosts.remove(0);
                    hosts.push(first);
                }
                drop(hosts);
                self.dns.clear_cache(None).await;
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
        }

        self.seeds.session.write().await.last_error = last_err.clone();
        if self.login_shared_account().await.is_ok() {
            return Ok(());
        }
        let mut tried = HashSet::new();
        if self.seeds.rescue_seed(&self.dns, &mut tried).await.is_ok() {
            return Ok(());
        }
        Err(last_err)
    }

    pub async fn reset_identity(&self) -> Result<Value, String> {
        self.seeds.reset_identity_only().await;
        self.live_resolve_cache.write().await.clear();
        self.ensure_session().await?;
        let sess = self.seeds.session.read().await;
        Ok(json!({
            "ok": true,
            "userId": sess.user_id,
            "sn": sess.sn,
            "usesSeed": sess.uses_seed,
            "isShared": sess.is_shared
        }))
    }

    fn text_field(v: Option<&Value>) -> String {
        match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string().trim_matches('"').to_string(),
        }
    }

    fn image_of(asset: &Value, kind: &str) -> String {
        if let Some(list) = asset.get("posterList").and_then(|v| v.as_array()) {
            for entry in list {
                if entry.get("fileType").and_then(|v| v.as_str()) == Some(kind) {
                    let u = entry.get("fileUrl").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if !u.is_empty() {
                        return u.to_string();
                    }
                }
            }
        }
        let keys: &[&str] = match kind {
            "icon" => &["iconUrl", "icon", "coverUrl", "cover", "posterUrl", "poster", "imageUrl", "image"],
            "poster" => &["posterUrl", "poster", "coverUrl", "cover", "iconUrl", "icon", "imageUrl", "image"],
            "stage" => &["backdropUrl", "backdrop", "landscapeUrl", "landscape", "wideImage", "bannerImage"],
            _ => &[],
        };
        for k in keys {
            if let Some(s) = asset.get(*k).and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
        String::new()
    }

    fn item_from_asset(asset: &Value, category: &str) -> Option<Value> {
        let cid = asset.get("contentId").and_then(|v| v.as_str()).unwrap_or("").trim();
        if cid.is_empty() {
            return None;
        }
        let prog_type = asset.get("programType").and_then(|v| v.as_str()).unwrap_or("movie").trim();
        let vol_count = asset
            .get("volumnCount")
            .or_else(|| asset.get("volumeCount"))
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(0);
        let is_series = prog_type == "teleplay" || prog_type == "series" || vol_count > 1;

        let genres: Vec<String> = asset
            .get("tags")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let rel = asset
            .get("releaseTime")
            .or_else(|| asset.get("releaseDate"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let year = if rel.len() >= 4 {
            rel[..4].to_string()
        } else {
            "—".to_string()
        };

        let icon = Self::image_of(asset, "icon");
        let poster_img = Self::image_of(asset, "poster");
        let stage = Self::image_of(asset, "stage");

        let poster = if !icon.is_empty() { icon } else { poster_img.clone() };
        let landscape = if !poster_img.is_empty() { poster_img.clone() } else { stage.clone() };
        let backdrop = if !stage.is_empty() { stage } else { poster_img };

        let score = match asset.get("score") {
            None | Some(Value::Null) => "—".to_string(),
            Some(Value::String(s)) if s.trim().is_empty() => "—".to_string(),
            Some(other) => Self::text_field(Some(other)),
        };

        Some(json!({
            "id": cid,
            "title": Self::text_field(asset.get("name").or_else(|| asset.get("title"))),
            "category": category,
            "kind": if is_series { "serie" } else { "película" },
            "score": score,
            "year": year,
            "duration": Self::text_field(asset.get("duration")),
            "genres": genres,
            "director": Self::text_field(asset.get("director")),
            "actors": Self::text_field(asset.get("actorDisplay").or_else(|| asset.get("actors"))),
            "synopsis": Self::text_field(asset.get("description").or_else(|| asset.get("synopsis"))),
            "poster": poster,
            "landscape": landscape,
            "backdrop": backdrop,
            "type": if is_series { "teleplay" } else { prog_type },
            "alias": Self::text_field(asset.get("alias")),
            "country": Self::text_field(asset.get("originalCountry").or_else(|| asset.get("country"))).trim().to_string(),
            "releaseDate": rel,
            "tagline": Self::text_field(asset.get("viewPoint").or_else(|| asset.get("tagline"))).trim().to_string(),
            "volumeCount": vol_count,
            "updateCount": asset.get("updateCount").and_then(|v| v.as_i64()).unwrap_or(0),
            "moreAudio": asset.get("moreAudio").cloned().unwrap_or(json!(0)),
            "moreSubtitle": asset.get("moreSubtitle").cloned().unwrap_or(json!(0)),
            "row": "",
            "streamUrl": "",
            "portal": true
        }))
    }

    async fn remember_item(&self, item: &Value) {
        if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
            let mut cache = self.item_cache.write().await;
            if cache.len() > 300 {
                cache.clear();
            }
            cache.insert(id.to_string(), item.clone());
        }
    }

    pub async fn home(&self, root: &str, page_num: u32) -> Result<Value, String> {
        let (root_key, column_code, category) = root_code_for(root);
        let page = page_num.max(1);
        let cache_key = format!("{}:{}", root_key, page);

        if let Some((at, items)) = self.tree_cache.read().await.get(&cache_key).cloned() {
            if now_ms().saturating_sub(at) < TREE_TTL_MS {
                return Ok(json!({ "root": root_key, "pageNum": page, "items": items, "cached": true }));
            }
        }

        let portal_fut = async {
            self.ensure_session().await?;
            let mut params = Map::new();
            params.insert("columnCode".into(), json!(column_code));
            params.insert("pageNum".into(), json!(page));
            params.insert("pageSize".into(), json!(60));
            params.insert("version".into(), json!(""));
            let res = self.call_portal("getNextColumns", params, true, false).await?;

            let mut items = Vec::new();
            if let Some(recs) = res.get("recommendList").and_then(|v| v.as_array()) {
                for rec in recs {
                    let row_name = Self::text_field(rec.get("name"));
                    if let Some(assets) = rec.get("assetList").and_then(|v| v.as_array()) {
                        for asset in assets {
                            if let Some(mut item) = Self::item_from_asset(asset, category) {
                                if let Some(obj) = item.as_object_mut() {
                                    obj.insert("row".into(), json!(row_name));
                                }
                                self.remember_item(&item).await;
                                items.push(item);
                            }
                        }
                    }
                }
            }
            Ok::<Vec<Value>, String>(items)
        };

        match tokio::time::timeout(std::time::Duration::from_secs(12), portal_fut).await {
            Ok(Ok(items)) if !items.is_empty() => {
                self.tree_cache
                    .write()
                    .await
                    .insert(cache_key, (now_ms(), Value::Array(items.clone())));
                Ok(json!({ "root": root_key, "pageNum": page, "items": items, "cached": false }))
            }
            _ => self.moviezone.home(&self.dns, root_key, page).await,
        }
    }

    pub async fn search(&self, value: &str, page_num: u32) -> Result<Value, String> {
        let q = value.trim();
        if q.is_empty() {
            return Ok(json!({ "items": [] }));
        }
        let page = page_num.max(1);
        let cache_key = format!("{}:p{}", q.to_lowercase(), page);
        if let Some((at, items)) = self.search_cache.read().await.get(&cache_key).cloned() {
            if now_ms().saturating_sub(at) < SEARCH_TTL_MS {
                return Ok(json!({ "items": items, "cached": true }));
            }
        }

        if self.ensure_session().await.is_ok() {
            let mut params = Map::new();
            params.insert("value".into(), json!(q));
            params.insert("type".into(), json!("1"));
            params.insert("columnId".into(), json!(""));
            params.insert("filter".into(), json!(""));
            params.insert("pageNum".into(), json!(page));
            params.insert("pageSize".into(), json!(50));

            if let Ok(res) = self.call_portal("v3/searchByName", params, true, false).await {
                let mut seen = HashSet::new();
                let mut items = Vec::new();
                if let Some(list) = res.get("searchItemList").and_then(|v| v.as_array()) {
                    for group in list {
                        if let Some(sub) = group.get("itemList").and_then(|v| v.as_array()) {
                            for asset in sub {
                                if let Some(item) = Self::item_from_asset(asset, "") {
                                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                    if !id.is_empty() && seen.insert(id) {
                                        self.remember_item(&item).await;
                                        items.push(item);
                                    }
                                }
                            }
                        }
                    }
                }
                if !items.is_empty() {
                    self.search_cache
                        .write()
                        .await
                        .insert(cache_key, (now_ms(), Value::Array(items.clone())));
                    return Ok(json!({
                        "items": items,
                        "total": res.get("totalSize").cloned().unwrap_or(json!(items.len())),
                        "cached": false
                    }));
                }
            }
        }

        self.moviezone.search(&self.dns, q, page).await
    }

    pub async fn detail(&self, content_id: &str) -> Result<Value, String> {
        let cid = content_id.trim();
        if cid.is_empty() {
            return Err("falta contentId".to_string());
        }
        if MovieZoneClient::is_moviezone_id(cid) {
            return self.moviezone.detail(&self.dns, cid).await;
        }
        self.ensure_session().await?;
        let cached = self.item_cache.read().await.get(cid).cloned();
        let primary_type = if cached
            .as_ref()
            .and_then(|c| c.get("kind").and_then(|v| v.as_str()))
            == Some("serie")
        {
            "0"
        } else {
            "1"
        };

        let mut res_opt = None;
        for call_type in [primary_type, if primary_type == "1" { "0" } else { "1" }] {
            let mut params = Map::new();
            params.insert("contentId".into(), json!(cid));
            params.insert("type".into(), json!(call_type));
            params.insert("sortType".into(), json!("0"));
            params.insert("language".into(), json!("en"));
            params.insert("macAddr".into(), json!(FIXED_MAC));
            if let Ok(r) = self.call_portal("v4/getItemData", params, true, false).await {
                if r.get("assetData").is_some() {
                    res_opt = Some(r);
                    break;
                }
            }
        }

        let Some(res) = res_opt else {
            if let Some(item) = cached {
                return Ok(json!({ "item": item, "episodes": [], "seasons": [] }));
            }
            return Err("el portal no devolvio datos del titulo".to_string());
        };

        let Some(asset) = res.get("assetData") else {
            return Err("el portal no devolvio datos del titulo".to_string());
        };

        let cat = cached
            .as_ref()
            .and_then(|c| c.get("category").and_then(|v| v.as_str()))
            .unwrap_or("");
        let mut item = Self::item_from_asset(asset, cat).unwrap_or_else(|| json!({ "id": cid }));
        if let Some(row) = cached.as_ref().and_then(|c| c.get("row").cloned()) {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("row".into(), row);
            }
        }
        self.remember_item(&item).await;

        let mut episodes = Vec::new();
        if let Some(eps) = asset.get("simpleProgramList").and_then(|v| v.as_array()) {
            for (idx, ep) in eps.iter().enumerate() {
                let eid = ep.get("contentId").and_then(|v| v.as_str()).unwrap_or("").trim();
                let num = ep
                    .get("seriesNumber")
                    .cloned()
                    .filter(|v| !v.is_null())
                    .unwrap_or_else(|| json!(idx + 1));
                episodes.push(json!({
                    "id": eid,
                    "title": Self::text_field(ep.get("name")),
                    "name": Self::text_field(ep.get("name")),
                    "number": num,
                    "duration": Self::text_field(ep.get("duration")),
                    "quality": Self::text_field(ep.get("quality")),
                    "picture": Self::text_field(
                        ep.get("picture").or_else(|| ep.get("pic")).or_else(|| ep.get("image"))
                            .or_else(|| ep.get("cover")).or_else(|| ep.get("posterUrl")).or_else(|| ep.get("poster"))
                    ),
                    "description": Self::text_field(
                        ep.get("description").or_else(|| ep.get("desc")).or_else(|| ep.get("synopsis"))
                    )
                }));
            }
        }

        let mut seasons = Vec::new();
        if let Some(ss) = asset.get("sameSeasonSeriesList").and_then(|v| v.as_array()) {
            for s in ss {
                let sid = s.get("contentId").and_then(|v| v.as_str()).unwrap_or("").trim();
                if !sid.is_empty() {
                    seasons.push(json!({
                        "id": sid,
                        "number": s.get("seasonNumber").cloned().unwrap_or(json!(1))
                    }));
                }
            }
        }

        Ok(json!({ "item": item, "episodes": episodes, "seasons": seasons }))
    }

    async fn get_slb(&self) -> Result<Value, String> {
        if let Some((at, slb)) = self.slb_cache.read().await.clone() {
            if now_ms().saturating_sub(at) < SLB_TTL_MS {
                return Ok(slb);
            }
        }
        let mut bean = Map::new();
        bean.insert("hasPay".into(), json!("0"));
        bean.insert("userIdentity".into(), json!("1"));
        bean.insert("type".into(), json!("merge"));
        bean.insert("appVer".into(), json!(APK_VERSION));
        bean.insert("lang".into(), json!("es"));
        bean.insert("encMediaSupported".into(), json!(1));
        bean.insert("liveCodeList".into(), json!(["masnew_live"]));
        bean.insert("appParams".into(), json!(""));
        bean.insert("reserve1".into(), json!(FIXED_RESERVE1));
        bean.insert("pipFlag".into(), json!("0"));

        for path in ["v15/getSlbInfo", "v14/getSlbInfo"] {
            if let Ok(slb) = self.call_portal(path, bean.clone(), true, true).await {
                *self.slb_cache.write().await = Some((now_ms(), slb.clone()));
                return Ok(slb);
            }
        }
        Err("el portal no expuso CDN".to_string())
    }

    fn with_https(addr: &str) -> String {
        let trimmed = addr.trim().trim_end_matches('/');
        if trimmed.starts_with("https://") {
            trimmed.to_string()
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            format!("https://{}", rest)
        } else {
            format!("https://{}", trimmed)
        }
    }

    fn vod_cdns(slb: &Value) -> Vec<(Vec<String>, String)> {
        let mut out = Vec::new();
        let list = slb.get("cdn_list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for pass in 0..2 {
            for cdn in &list {
                if cdn.get("tag").and_then(|v| v.as_str()).unwrap_or("").trim() != "vod" {
                    continue;
                }
                let urls = cdn.get("url_list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                for u in urls {
                    let auth = u.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let tag = u.get("tag").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let sign_type = u.get("sign_type").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let ok = if pass == 0 {
                        (sign_type == "cfl" || auth.contains("sign_type=cfl")) && tag == "free"
                    } else {
                        !auth.is_empty() && (tag == "free" || auth.contains("tag=free"))
                    };
                    if ok {
                        let main = cdn.get("main_addr").and_then(|v| v.as_str()).unwrap_or("");
                        let spared = cdn.get("spared_addr").and_then(|v| v.as_str()).unwrap_or("");
                        let mut bases = vec![Self::with_https(main)];
                        if !spared.trim().is_empty() {
                            let sb = Self::with_https(spared);
                            if !bases.contains(&sb) {
                                bases.push(sb);
                            }
                        }
                        out.push((bases, auth.to_string()));
                        break;
                    }
                }
            }
            if !out.is_empty() {
                break;
            }
        }
        out
    }

    fn collect_tracks(episode: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        if let Some(groups) = episode.get("totalMovieList").and_then(|v| v.as_array()) {
            for g in groups {
                if let Some(movies) = g.get("movieList").and_then(|v| v.as_array()) {
                    for m in movies {
                        if !m.get("contentId").and_then(|v| v.as_str()).unwrap_or("").trim().is_empty() {
                            out.push(m.clone());
                        }
                    }
                }
            }
        }
        out.sort_by_key(|t| {
            let codec = t.get("encodeFormat").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let fmt = t.get("videoFormat").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let audio = t.get("audioInfo").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let mut score: i32 = 0;
            if codec.contains("h264") || codec.contains("avc") {
                score += 0;
            } else if codec.contains("h265") || codec.contains("hevc") {
                score += 80;
            } else {
                score += 160;
            }
            if fmt != "mp4" {
                score += 2000;
            }
            if audio.contains("latino") || audio.contains("latam") || audio.contains("419") {
                score += 0;
            } else if audio.contains("es") {
                score += 50;
            } else if audio.contains("en") {
                score += 250;
            } else {
                score += 300;
            }
            score
        });
        out
    }

    fn subtitle_list(episode: &Value) -> Vec<Value> {
        let mut subs = Vec::new();
        if let Some(list) = episode.get("subtitleList").and_then(|v| v.as_array()) {
            for s in list.iter().take(30) {
                if let Some(file) = s.pointer("/file/0") {
                    let u = file.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if !u.is_empty() {
                        subs.push(json!({
                            "lang": s.get("language").and_then(|v| v.as_str()).unwrap_or("").trim(),
                            "url": u,
                            "format": file.get("fileType").and_then(|v| v.as_str()).unwrap_or("srt").trim()
                        }));
                    }
                }
            }
        }
        subs
    }

    fn duration_seconds(raw: &Value) -> u64 {
        let s = Self::text_field(Some(raw)).trim().to_string();
        if s.is_empty() {
            return 0;
        }
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() == 3 {
            if let (Ok(h), Ok(m), Ok(sec)) = (
                parts[0].parse::<u64>(),
                parts[1].parse::<u64>(),
                parts[2].parse::<u64>(),
            ) {
                return h * 3600 + m * 60 + sec;
            }
        }
        if let Ok(f) = s.parse::<f64>() {
            if f > 100_000.0 {
                (f / 1000.0) as u64
            } else {
                f as u64
            }
        } else {
            0
        }
    }

    fn track_summary(t: &Value) -> Value {
        json!({
            "codec": Self::text_field(t.get("encodeFormat")).trim().to_uppercase(),
            "format": Self::text_field(t.get("videoFormat")).trim().to_lowercase(),
            "quality": Self::text_field(t.get("quality")).trim(),
            "height": t.get("videoHeight").or_else(|| t.get("height")).cloned().unwrap_or(json!(0)),
            "bitrateKbps": 0,
            "frameRate": 0
        })
    }

    async fn load_play(&self, content_id: &str, series_id: &str) -> Result<Value, String> {
        let cid = content_id.trim();
        let sid = series_id.trim();
        let key = format!("{}:{}", cid, sid);
        if let Some((at, val)) = self.play_cache.read().await.get(&key).cloned() {
            if now_ms().saturating_sub(at) < PLAY_TTL_MS {
                return Ok(val);
            }
        }

        self.ensure_session().await?;
        let mut params = Map::new();
        params.insert("contentId".into(), json!(cid));
        params.insert("seriesContentId".into(), json!(sid));
        params.insert("startTime".into(), json!(0));
        params.insert("type".into(), json!("1"));
        params.insert("columnId".into(), json!(0));
        params.insert("authType".into(), json!(""));

        let res = self.call_portal("v10/startPlayVOD", params, true, true).await?;
        let ep = res
            .pointer("/episodeList/0")
            .cloned()
            .ok_or_else(|| "el portal no devolvio pistas de video".to_string())?;
        let tracks = Self::collect_tracks(&ep);
        if tracks.is_empty() {
            return Err("el portal no devolvio pistas de video".to_string());
        }
        let bundle = json!({ "play": res, "episode": ep, "tracks": tracks });
        self.play_cache.write().await.insert(key, (now_ms(), bundle.clone()));
        Ok(bundle)
    }

    pub async fn media_info(&self, content_id: &str, series_id: &str) -> Result<Value, String> {
        if MovieZoneClient::is_moviezone_id(content_id) || MovieZoneClient::is_moviezone_id(series_id) {
            return Ok(json!({
                "name": "MovieZone",
                "audio": "Español Latino",
                "subtitles": [],
                "tracks": [{ "index": 0, "quality": "HD", "videoCodec": "h264", "audioCodec": "aac", "audio": "Español Latino" }],
                "selected": { "index": 0, "quality": "HD", "videoCodec": "h264", "audioCodec": "aac", "audio": "Español Latino" },
                "duration": 0
            }));
        }
        let play_data = self.load_play(content_id, series_id).await?;
        let tracks = play_data.get("tracks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let first = tracks.first().cloned().unwrap_or_else(|| json!({}));
        let ep = play_data.get("episode").cloned().unwrap_or_else(|| json!({}));
        let play = play_data.get("play").cloned().unwrap_or_else(|| json!({}));
        let dur_raw = first
            .get("duration")
            .or_else(|| ep.get("duration"))
            .or_else(|| play.get("duration"))
            .cloned()
            .unwrap_or(Value::Null);

        Ok(json!({
            "name": Self::text_field(play.get("name")),
            "audio": Self::text_field(first.get("audioInfo")).trim().to_string(),
            "subtitles": Self::subtitle_list(&ep),
            "tracks": tracks.iter().map(Self::track_summary).collect::<Vec<_>>(),
            "selected": Self::track_summary(&first),
            "duration": Self::duration_seconds(&dur_raw)
        }))
    }

    pub async fn resolve_vod(
        &self,
        content_id: &str,
        series_id: &str,
        track_index: Option<usize>,
    ) -> Result<Value, String> {
        if MovieZoneClient::is_moviezone_id(content_id) || MovieZoneClient::is_moviezone_id(series_id) {
            return self.moviezone.resolve(&self.dns, content_id, Some(series_id)).await;
        }
        let play_data = match self.load_play(content_id, series_id).await {
            Ok(d) => d,
            Err(orig_err) => {
                let cached_item = {
                    let guard = self.item_cache.read().await;
                    guard
                        .get(content_id)
                        .cloned()
                        .or_else(|| {
                            if !series_id.is_empty() {
                                guard.get(series_id).cloned()
                            } else {
                                None
                            }
                        })
                };
                if let Some(item) = cached_item {
                    let raw_title = item
                        .get("title")
                        .or_else(|| item.get("name"))
                        .or_else(|| item.get("alias"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let title = Regex::new(r"\s*\(\d{4}\)\s*")
                        .ok()
                        .map(|re| re.replace_all(raw_title, "").trim().to_string())
                        .unwrap_or_else(|| raw_title.trim().to_string());
                    if !title.is_empty() {
                        if let Ok(search_res) = self.moviezone.search(&self.dns, &title, 1).await {
                            if let Some(cand) = search_res.pointer("/items/0") {
                                let cid = cand.get("id").and_then(|v| v.as_str()).unwrap_or("");
                                let ctype = cand.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                let ckind = cand.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                                if !cid.is_empty() && (ctype == "teleplay" || ckind == "serie") {
                                    if let Ok(det) = self.moviezone.detail(&self.dns, cid).await {
                                        if let Some(ep_id) = det.pointer("/episodes/0/id").and_then(|v| v.as_str()) {
                                            if let Ok(mz) = self.moviezone.resolve(&self.dns, ep_id, Some(cid)).await {
                                                return Ok(mz);
                                            }
                                        }
                                    }
                                }
                                if !cid.is_empty() {
                                    if let Ok(mz) = self.moviezone.resolve(&self.dns, cid, None).await {
                                        return Ok(mz);
                                    }
                                }
                            }
                        }
                    }
                }
                return Err(orig_err);
            }
        };

        let tracks = play_data.get("tracks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let idx = track_index.filter(|i| *i < tracks.len()).unwrap_or(0);
        let chosen = tracks.get(idx).cloned().ok_or_else(|| "sin pista".to_string())?;
        let license = chosen
            .pointer("/licenseList/0/license")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if license.is_empty() {
            return Err("el portal no devolvio licencia de reproduccion".to_string());
        }

        let slb = self.get_slb().await?;
        let cdns = Self::vod_cdns(&slb);
        if cdns.is_empty() {
            return Err("el portal no expuso CDN de vod libre".to_string());
        }

        let fmt = chosen.get("videoFormat").and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
        let ext = if fmt == "ts" { "ts" } else { "mp4" };
        let vod_cid = chosen.get("contentId").and_then(|v| v.as_str()).unwrap_or("").trim();
        let media_path = format!("/vod/{}_media.{}", vod_cid, ext);

        let make_headers = |auth: &str| {
            let mut h = HashMap::new();
            h.insert("Content-Auth".to_string(), auth.to_string());
            h.insert("Content-License".to_string(), license.clone());
            h.insert("User-Agent".to_string(), UA_CDN.to_string());
            h.insert("App".to_string(), APP_ID.to_string());
            h.insert("App-Version".to_string(), APK_VERSION.to_string());
            h
        };

        let primary_url = format!("{}{}", cdns[0].0[0], media_path);
        let primary_headers = make_headers(&cdns[0].1);

        let mut backups = Vec::new();
        for (h_idx, (bases, auth)) in cdns.iter().enumerate() {
            for (b_idx, base) in bases.iter().enumerate() {
                if h_idx == 0 && b_idx == 0 {
                    continue;
                }
                backups.push(json!({
                    "url": format!("{}{}", base, media_path),
                    "headers": make_headers(auth)
                }));
            }
        }

        let ep = play_data.get("episode").cloned().unwrap_or_else(|| json!({}));
        let play = play_data.get("play").cloned().unwrap_or_else(|| json!({}));
        let dur_raw = chosen
            .get("duration")
            .or_else(|| ep.get("duration"))
            .or_else(|| play.get("duration"))
            .cloned()
            .unwrap_or(Value::Null);

        Ok(json!({
            "url": primary_url,
            "mime": if ext == "ts" { "video/mp2t" } else { "video/mp4" },
            "codec": Self::text_field(chosen.get("encodeFormat")).trim().to_uppercase(),
            "quality": Self::text_field(chosen.get("quality")).trim(),
            "duration": Self::duration_seconds(&dur_raw),
            "selectedTrack": Self::track_summary(&chosen),
            "availableTracks": tracks.iter().map(Self::track_summary).collect::<Vec<_>>(),
            "trackIndex": idx,
            "audio": Self::text_field(chosen.get("audioInfo")).trim().to_string(),
            "headers": primary_headers,
            "backupUrls": backups,
            "subtitles": Self::subtitle_list(&ep),
            "name": Self::text_field(play.get("name"))
        }))
    }

    pub async fn get_live_categories(&self) -> Result<Vec<Value>, String> {
        if let Some(hit) = self.live_categories_cache.read().await.clone() {
            if !hit.is_empty() {
                return Ok(hit);
            }
        }
        self.ensure_session().await?;
        let mut params = Map::new();
        params.insert("columnCode".into(), json!("masnew_live"));
        params.insert("pageNum".into(), json!(1));
        params.insert("pageSize".into(), json!(200));
        params.insert("version".into(), json!(""));

        let res = self.call_portal("getNextColumns", params, true, false).await?;
        let mut out = Vec::new();
        if let Some(recs) = res.get("recommendList").and_then(|v| v.as_array()) {
            for (idx, rec) in recs.iter().enumerate() {
                if let Some(id) = rec.get("columnId") {
                    if !id.is_null() {
                        let name = rec
                            .get("name")
                            .or_else(|| rec.get("title"))
                            .or_else(|| rec.get("alias"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("Categoría {}", idx + 1));
                        out.push(json!({
                            "id": id,
                            "name": name,
                            "code": rec.get("code").and_then(|v| v.as_str()).unwrap_or("")
                        }));
                    }
                }
            }
        }
        *self.live_categories_cache.write().await = Some(out.clone());
        Ok(out)
    }

    pub async fn get_live_channels(
        &self,
        column_id: Option<Value>,
        page_num: u32,
        page_size: u32,
    ) -> Result<(Vec<Value>, u32, bool), String> {
        let page = page_num.max(1);
        let size = page_size.clamp(1, 250);
        self.ensure_session().await?;

        let mut params = Map::new();
        params.insert("columnId".into(), column_id.unwrap_or_else(|| json!(76182)));
        params.insert("dataVersion".into(), json!(""));
        params.insert("pageSize".into(), json!(size));
        params.insert("pageNum".into(), json!(page));
        params.insert("expireTimeStr".into(), json!(""));

        let res = self.call_portal("v6/getLiveData", params, true, false).await?;
        let raw_list = res.get("channelList").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let has_more = raw_list.len() >= size as usize;

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for ch in raw_list {
            let code = ch.get("channelCode").and_then(|v| v.as_str()).unwrap_or("");
            if code.is_empty() || !seen.insert(code.to_string()) {
                continue;
            }
            let mut logo = Self::text_field(ch.get("posterUrl"));
            if logo.is_empty() {
                logo = Self::text_field(ch.pointer("/posterList/0/fileUrl"));
            }
            let name = ch
                .get("name")
                .or_else(|| ch.get("alias"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("Canal {}", out.len() + 1));
            let item = json!({
                "channelCode": code,
                "index": ch.get("channelNumber").cloned().unwrap_or_else(|| json!(out.len() + 1)),
                "name": name,
                "logo": logo,
                "uhd": ch.get("quality").and_then(|v| v.as_str()) == Some("3"),
                "fav": ch.get("isFav").and_then(|v| v.as_bool()).unwrap_or(false),
                "now": "En vivo",
                "next": "",
                "time": "",
                "liveAddressList": ch.get("liveAddressList").cloned().unwrap_or_else(|| json!([]))
            });
            self.live_channel_cache.write().await.insert(code.to_string(), item.clone());
            out.push(item);
        }

        Ok((out, page, has_more))
    }

    fn bare_host(addr: &str) -> String {
        let s = addr
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        s.split('/').next().unwrap_or("").to_string()
    }

    fn live_cdns_of(slb: &Value) -> Vec<(String, String)> {
        let list = slb.get("cdn_list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push_cdn = |addr: &str, auth: &str| {
            let h = Self::bare_host(addr);
            if !h.is_empty() && seen.insert(h.clone()) {
                out.push((h, auth.to_string()));
            }
        };

        for pass in 0..2 {
            for item in &list {
                if item.get("tag").and_then(|v| v.as_str()) != Some("live") {
                    continue;
                }
                let urls = item.get("url_list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                for u in urls {
                    let auth = u.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let sign = u.get("sign_type").and_then(|v| v.as_str()).unwrap_or("");
                    let match_pass = if pass == 0 {
                        sign == "cfl" || auth.contains("sign_type=cfl")
                    } else {
                        auth.contains("token=")
                    };
                    if match_pass {
                        let main = item.get("main_addr").and_then(|v| v.as_str()).unwrap_or("");
                        let spared = item.get("spared_addr").and_then(|v| v.as_str()).unwrap_or("");
                        push_cdn(main, auth);
                        if !spared.is_empty() {
                            push_cdn(spared, auth);
                        }
                    }
                }
            }
        }
        out
    }

    pub async fn invalidate_live_channel(&self, channel_code: &str) {
        let trimmed = channel_code.trim();
        let mut cache = self.live_resolve_cache.write().await;
        if trimmed.is_empty() {
            cache.clear();
        } else {
            cache.remove(trimmed);
        }
    }

    pub async fn resolve_live_portal(&self, channel_code: &str, force: bool) -> Result<Value, String> {
        if force {
            self.live_resolve_cache.write().await.remove(channel_code);
        } else if let Some((at, stream)) = self.live_resolve_cache.read().await.get(channel_code).cloned() {
            if now_ms().saturating_sub(at) < LIVE_RESOLVE_CACHE_MS {
                return Ok(stream);
            }
        }

        self.ensure_session().await?;

        let mut tried_seeds = HashSet::new();
        {
            let sess = self.seeds.session.read().await;
            if sess.uses_seed {
                if let Some(ref s) = sess.seed {
                    tried_seeds.insert(SeedManager::seed_identity(s));
                }
            }
        }

        let mut live_res = None;
        for attempt in 0..5 {
            for bean in [
                json!({ "channelCode": channel_code, "type": "1" }),
                json!({ "channelCode": channel_code, "columnId": "76182", "type": "1" }),
                json!({ "channelCode": channel_code, "columnId": 0, "type": "1" }),
            ] {
                let map: Map<String, Value> = serde_json::from_value(bean).unwrap_or_default();
                if let Ok(r) = self.call_portal("v4/startPlayLive", map, true, true).await {
                    live_res = Some(r);
                    break;
                }
            }
            if live_res.is_some() {
                break;
            }
            if attempt < 3 {
                if let Some(next_seed) = self.seeds.pick_seed(&tried_seeds).await {
                    tried_seeds.insert(SeedManager::seed_identity(&next_seed));
                    self.seeds.adopt_seed(&next_seed).await;
                    continue;
                }
            }
            let is_shared = self.seeds.session.read().await.is_shared;
            if !is_shared && self.login_shared_account().await.is_ok() {
                continue;
            }
            break;
        }

        let live_res = live_res.ok_or_else(|| "el portal no respondio para el canal".to_string())?;
        let list = live_res
            .get("liveAddressList")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let chosen = list
            .iter()
            .find(|a| a.get("playCode").is_some() && a.get("license").is_some())
            .or_else(|| list.first())
            .cloned()
            .ok_or_else(|| "el portal no devolvio licencia para el canal".to_string())?;

        let license = chosen.get("license").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if license.is_empty() {
            return Err("el portal no devolvio licencia para el canal".to_string());
        }
        let play_code = chosen
            .get("playCode")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(channel_code);

        let slb = self.get_slb().await?;
        let cdns = Self::live_cdns_of(&slb);
        if cdns.is_empty() {
            return Err("el portal no expuso CDN de vivo".to_string());
        }

        let tok_re = Regex::new(r"token=([0-9a-fA-F]{32})").unwrap();
        let make_cdn_headers = |auth_base: &str| -> Value {
            let tok = tok_re
                .captures(auth_base)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str())
                .unwrap_or("");
            let moment = now_ms();
            let sig = sign_o3(tok, moment);
            let content_auth = format!(
                "{}&sign2_method=sign_o3&instance=0&start_moment={}&sign2={}",
                auth_base, moment, sig
            );
            json!({
                "Content-Auth": content_auth,
                "Content-License": license,
                "User-Agent": UA_CDN,
                "App": APP_ID,
                "App-Version": "49902",
                "X-Buffer": "0"
            })
        };

        let primary = &cdns[0];
        let stream_url = format!("http://{}/live/{}.m3u8", primary.0, play_code);
        let primary_headers = make_cdn_headers(&primary.1);

        let backups: Vec<Value> = cdns
            .iter()
            .skip(1)
            .map(|(h, auth)| {
                json!({
                    "url": format!("http://{}/live/{}.m3u8", h, play_code),
                    "headers": make_cdn_headers(auth)
                })
            })
            .collect();

        let cached_name = self
            .live_channel_cache
            .read()
            .await
            .get(channel_code)
            .and_then(|c| c.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()));
        let ch_name = chosen
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or(cached_name)
            .unwrap_or_else(|| channel_code.to_string());

        let result = json!({
            "url": stream_url,
            "backupUrls": backups,
            "mime": "application/x-mpegurl",
            "headers": primary_headers,
            "name": ch_name
        });

        self.live_resolve_cache
            .write()
            .await
            .insert(channel_code.to_string(), (now_ms(), result.clone()));
        Ok(result)
    }

    pub async fn fetch_m3u(&self, target_url: &str) -> Result<Vec<Value>, String> {
        let parsed = url::Url::parse(target_url).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("").to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
        let ip = if !host.is_empty() && !is_ipv4(&host) {
            self.dns.resolve_ip(&host, true).await.unwrap_or_else(|_| host.clone())
        } else {
            host.clone()
        };
        let client = self.dns.build_pinned_client(&host, &ip, port, 20_000, true).await?;
        let resp = client
            .get(target_url)
            .header(
                "User-Agent",
                "Mozilla/5.0 (SmartHub; SMART-TV; U; Linux/SmartTV) AppleWebKit/538.1+",
            )
            .send()
            .await
            .map_err(|e| format!("Error descargando addon: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} al descargar addon", resp.status().as_u16()));
        }
        let body = resp.text().await.map_err(|e| e.to_string())?;
        Ok(Self::parse_m3u(&body))
    }

    pub fn parse_m3u(text: &str) -> Vec<Value> {
        let logo_re = Regex::new(r#"tvg-logo=["']([^"']+)["']"#).unwrap();
        let group_re = Regex::new(r#"group-title=["']([^"']+)["']"#).unwrap();
        let name_re = Regex::new(r#"tvg-name=["']([^"']+)["']"#).unwrap();
        let mut out = Vec::new();
        let mut current: Option<(String, String, String)> = None;

        for raw in text.lines() {
            let line = raw.trim();
            if let Some(rest) = line.strip_prefix("#EXTINF:") {
                let (attrs, title_part) = match rest.find(',') {
                    Some(comma) => (&rest[..comma], rest[comma + 1..].trim().to_string()),
                    None => (rest, String::new()),
                };
                let logo = logo_re
                    .captures(attrs)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default();
                let group = group_re
                    .captures(attrs)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_else(|| "Addon".to_string());
                let mut name = title_part;
                if name.is_empty() {
                    if let Some(c) = name_re.captures(attrs) {
                        name = c[1].to_string();
                    }
                }
                if name.is_empty() {
                    name = format!("Canal {}", out.len() + 1);
                }
                current = Some((name, logo, group));
            } else if let Some(grp) = line.strip_prefix("#EXTGRP:") {
                if let Some((_, _, ref mut g)) = current {
                    if g == "Addon" && !grp.trim().is_empty() {
                        *g = grp.trim().to_string();
                    }
                }
            } else if !line.is_empty() && !line.starts_with('#') {
                if let Some((name, logo, group)) = current.take() {
                    let idx = out.len() + 1;
                    out.push(json!({
                        "name": name,
                        "logo": logo,
                        "group": group,
                        "isAddon": true,
                        "now": "En vivo",
                        "fav": false,
                        "url": line,
                        "streamUrl": line,
                        "channelCode": format!("m3u_{}", idx),
                        "index": idx
                    }));
                }
            }
        }
        out
    }

    pub async fn diagnostics(&self) -> Value {
        let mut hosts_out = Vec::new();
        let host_list = self.hosts.read().await.clone();
        for h in host_list.iter().take(4) {
            let doh = self.dns.resolve(h, true, true).await;
            let sys = self.dns.system_lookup(h).await;
            let doh_ips = doh.as_ref().map(|r| r.ips.clone()).unwrap_or_default();
            let sys_ips = sys.as_ref().ok().cloned().unwrap_or_default();
            let tcp_ok = if let Some(ip) = doh_ips.first().or_else(|| sys_ips.first()) {
                self.dns.probe_tcp(ip, 443).await.is_ok()
            } else {
                false
            };
            let verdict = if tcp_ok {
                if !sys_ips.is_empty() && !doh_ips.is_empty() && sys_ips[0] != doh_ips[0] {
                    "dns-distinto"
                } else {
                    "ok"
                }
            } else {
                "sin-tcp"
            };
            hosts_out.push(json!({
                "host": h,
                "system": { "ok": sys.is_ok(), "ips": sys_ips },
                "doh": { "ok": doh.is_ok(), "ips": doh_ips },
                "tcp443": { "ok": tcp_ok },
                "verdict": verdict
            }));
        }

        let sess = self.seeds.session.read().await.clone();
        let seeds = self.seeds.seed_status().await;
        json!({
            "verdict": if hosts_out.iter().any(|h| h.get("verdict").and_then(|v| v.as_str()) == Some("ok") || h.get("verdict").and_then(|v| v.as_str()) == Some("dns-distinto")) { "ok" } else { "sin-salida" },
            "hosts": hosts_out,
            "providers": [],
            "version": env!("CARGO_PKG_VERSION"),
            "layers": {
                "session": {
                    "ready": sess.ready,
                    "usingSeed": sess.uses_seed,
                    "userId": if sess.user_id.is_empty() { "" } else { "ok" },
                    "lastError": sess.last_error
                },
                "seeds": seeds
            }
        })
    }
}
