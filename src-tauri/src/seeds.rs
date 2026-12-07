use crate::dns_doh::{now_ms, DnsDoh};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

pub const KINO_SEED_URL: &str = "https://x.xkplugins.site/seed";
pub const KINO_BEARER_DEFAULT: &str = "UPdTgzYTsjit9K1MvT_KbCMnXOLOXeeWn3fYzluESfY";
pub const SEED_URL: &str =
    "https://raw.githubusercontent.com/cristianco7/XUPER-HYDRA-PORT-WEBOS/seeds/seeds.json";
pub const SHARED_EMAIL: &str = "kinoplayer@outlook.es";
pub const SHARED_PASSWORD_SALT: &str = "cloudstream";
pub const SHARED_PASSWORD_RAW: &str = "Cris2337677";

pub const SEED_MAX: usize = 200;
pub const SEED_MIN_LIFE_MS: u64 = 300_000;
pub const SEED_LOW_POOL: usize = 10;
pub const SEED_POOL_FRESH_MS: u64 = 600_000;
pub const SEED_REFRESH_COOLDOWN_MS: u64 = 10_000;
pub const SEED_FAILED_COOLDOWN_MS: u64 = 30_000;
pub const DEAD_SEED_MS: u64 = 21_600_000;
pub const SESSION_FILE_MS: u64 = 5_400_000;
pub const SESSION_MAX_AGE_MS: u64 = 21_600_000;

const EMBEDDED_SEEDS_FALLBACK: &str =
    include_str!("../../webos/services/com.webosflux.xuptertv.fidelity.service/seeds-fallback.json");

pub fn is_session_dead_code(code: &str) -> bool {
    matches!(
        code,
        "aaa100027"
            | "aaa100028"
            | "aaa100080"
            | "aaa100082"
            | "aaa100083"
            | "portal200001"
    )
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SeedEntry {
    #[serde(default)]
    pub sn: String,
    #[serde(rename = "userId", default)]
    pub user_id: String,
    #[serde(rename = "userToken", default)]
    pub user_token: String,
    #[serde(default)]
    pub customer: Option<String>,
    #[serde(rename = "jwtToken", default)]
    pub jwt_token: Option<String>,
    #[serde(default)]
    pub exp: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub sn: String,
    #[serde(rename = "userId")]
    pub user_id: String,
    #[serde(rename = "userToken")]
    pub user_token: String,
    #[serde(rename = "snToken")]
    pub sn_token: String,
    #[serde(rename = "jwtToken")]
    pub jwt_token: String,
    pub ready: bool,
    #[serde(rename = "usesSeed")]
    pub uses_seed: bool,
    #[serde(rename = "isShared")]
    pub is_shared: bool,
    pub at: u64,
    #[serde(rename = "lastError")]
    pub last_error: String,
    pub seed: Option<SeedEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredSession {
    sn: String,
    #[serde(rename = "userId")]
    user_id: String,
    #[serde(rename = "userToken")]
    user_token: String,
    #[serde(rename = "snToken", default)]
    sn_token: String,
    #[serde(rename = "isShared", default)]
    is_shared: bool,
    at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SeedFilePayload {
    #[serde(default)]
    at: u64,
    #[serde(default)]
    seeds: Vec<SeedEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SeedStatus {
    pub pool: usize,
    pub total: usize,
    #[serde(rename = "freshAt")]
    pub fresh_at: u64,
    #[serde(rename = "usingSeed")]
    pub using_seed: bool,
    #[serde(rename = "isShared")]
    pub is_shared: bool,
    pub dead: usize,
    pub url: &'static str,
    #[serde(rename = "lastError")]
    pub last_error: String,
}

#[derive(Clone)]
pub struct SeedManager {
    data_dir: PathBuf,
    pub session: Arc<RwLock<SessionState>>,
    pool: Arc<RwLock<Vec<SeedEntry>>>,
    seeds_at: Arc<RwLock<u64>>,
    dead_seeds: Arc<RwLock<HashMap<String, u64>>>,
    kino_bearer: Arc<RwLock<String>>,
    last_seed_failure: Arc<RwLock<u64>>,
    last_seed_error: Arc<RwLock<String>>,
}

impl SeedManager {
    pub fn new(data_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let mgr = Self {
            data_dir,
            session: Arc::new(RwLock::new(SessionState::default())),
            pool: Arc::new(RwLock::new(Vec::new())),
            seeds_at: Arc::new(RwLock::new(0)),
            dead_seeds: Arc::new(RwLock::new(HashMap::new())),
            kino_bearer: Arc::new(RwLock::new(KINO_BEARER_DEFAULT.to_string())),
            last_seed_failure: Arc::new(RwLock::new(0)),
            last_seed_error: Arc::new(RwLock::new(String::new())),
        };
        mgr.load_sync();
        mgr
    }

    fn session_file(&self) -> PathBuf {
        self.data_dir.join("xuper-session.json")
    }
    fn seed_file(&self) -> PathBuf {
        self.data_dir.join("xuper-seeds.json")
    }
    fn dead_file(&self) -> PathBuf {
        self.data_dir.join("xuper-seeds-dead.json")
    }
    fn bearer_file(&self) -> PathBuf {
        self.data_dir.join("xuper-bearer.json")
    }

    fn load_sync(&self) {
        if let Ok(raw) = std::fs::read_to_string(self.bearer_file()) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(b) = v.get("bearer").and_then(|x| x.as_str()) {
                    if !b.trim().is_empty() {
                        if let Ok(mut guard) = self.kino_bearer.try_write() {
                            *guard = b.trim().to_string();
                        }
                    }
                }
            }
        }

        let mut loaded_pool = Vec::new();
        let mut loaded_at = 0u64;
        if let Ok(raw) = std::fs::read_to_string(self.seed_file()) {
            if let Ok(parsed) = serde_json::from_str::<SeedFilePayload>(&raw) {
                if !parsed.seeds.is_empty() {
                    loaded_pool = parsed.seeds;
                    loaded_at = parsed.at;
                }
            }
        }
        if loaded_pool.is_empty() {
            if let Ok(parsed) = serde_json::from_str::<SeedFilePayload>(EMBEDDED_SEEDS_FALLBACK) {
                loaded_pool = parsed.seeds;
                loaded_at = 0;
            }
        }
        if let Ok(mut guard) = self.pool.try_write() {
            *guard = loaded_pool;
        }
        if let Ok(mut guard) = self.seeds_at.try_write() {
            *guard = loaded_at;
        }

        if let Ok(raw) = std::fs::read_to_string(self.dead_file()) {
            if let Ok(dead) = serde_json::from_str::<HashMap<String, u64>>(&raw) {
                if let Ok(mut guard) = self.dead_seeds.try_write() {
                    *guard = dead;
                }
            }
        }

        if let Ok(raw) = std::fs::read_to_string(self.session_file()) {
            if let Ok(s) = serde_json::from_str::<StoredSession>(&raw) {
                if !s.user_id.is_empty()
                    && !s.user_token.is_empty()
                    && now_ms().saturating_sub(s.at) <= SESSION_FILE_MS
                    && !is_session_dead_code(&s.user_id)
                {
                    if let Ok(mut guard) = self.session.try_write() {
                        guard.sn = s.sn;
                        guard.user_id = s.user_id;
                        guard.user_token = s.user_token;
                        guard.sn_token = s.sn_token;
                        guard.is_shared = s.is_shared;
                        guard.at = s.at;
                        guard.ready = true;
                        guard.uses_seed = false;
                    }
                }
            }
        }
    }

    pub fn seed_identity(seed: &SeedEntry) -> String {
        let tok = seed.user_token.trim();
        let tail = if tok.len() > 6 {
            &tok[tok.len() - 6..]
        } else {
            tok
        };
        format!("{}|{}", seed.sn.trim(), tail)
    }

    pub async fn save_stored_session(&self) {
        let sess = self.session.read().await;
        if sess.user_id.is_empty() || sess.user_token.is_empty() || sess.uses_seed {
            return;
        }
        let payload = StoredSession {
            sn: sess.sn.clone(),
            user_id: sess.user_id.clone(),
            user_token: sess.user_token.clone(),
            sn_token: sess.sn_token.clone(),
            is_shared: sess.is_shared,
            at: if sess.at > 0 { sess.at } else { now_ms() },
        };
        if let Ok(text) = serde_json::to_string(&payload) {
            let _ = std::fs::write(self.session_file(), text);
        }
    }

    pub async fn clear_stored_session(&self) {
        let _ = std::fs::remove_file(self.session_file());
    }

    pub async fn set_manual_session(&self, user_id: &str, user_token: &str, sn: &str) -> bool {
        if user_id.trim().is_empty() || user_token.trim().is_empty() {
            return false;
        }
        {
            let mut sess = self.session.write().await;
            sess.user_id = user_id.trim().to_string();
            sess.user_token = user_token.trim().to_string();
            if !sn.trim().is_empty() {
                sess.sn = sn.trim().to_lowercase();
            }
            sess.sn_token.clear();
            sess.seed = None;
            sess.uses_seed = false;
            sess.is_shared = false;
            sess.at = now_ms();
            sess.ready = true;
            sess.last_error.clear();
        }
        self.save_stored_session().await;
        true
    }

    pub async fn set_kino_bearer(&self, bearer: &str) {
        let trimmed = bearer.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        *self.kino_bearer.write().await = trimmed.clone();
        let _ = std::fs::write(
            self.bearer_file(),
            serde_json::json!({ "bearer": trimmed }).to_string(),
        );
    }

    pub async fn mark_seed_dead(&self, seed: &SeedEntry) {
        let id = Self::seed_identity(seed);
        if id.is_empty() || id == "|" {
            return;
        }
        let mut dead = self.dead_seeds.write().await;
        dead.insert(id, now_ms());
        if dead.len() > SEED_MAX {
            let mut entries: Vec<(String, u64)> = dead.iter().map(|(k, v)| (k.clone(), *v)).collect();
            entries.sort_by(|a, b| b.1.cmp(&a.1));
            entries.truncate(SEED_MAX);
            *dead = entries.into_iter().collect();
        }
        if let Ok(json) = serde_json::to_string(&*dead) {
            let _ = std::fs::write(self.dead_file(), json);
        }
    }

    async fn usable_seeds_internal(&self, include_expired: bool) -> Vec<SeedEntry> {
        let now = now_ms();
        let pool = self.pool.read().await;
        let dead = self.dead_seeds.read().await;
        let mut fresh = Vec::new();
        let mut all_non_dead = Vec::new();

        for s in pool.iter() {
            if s.user_id.trim().is_empty() || s.user_token.trim().is_empty() {
                continue;
            }
            let id = Self::seed_identity(s);
            if let Some(dead_at) = dead.get(&id) {
                if now.saturating_sub(*dead_at) < DEAD_SEED_MS {
                    continue;
                }
            }
            all_non_dead.push(s.clone());
            let expired = matches!(s.exp, Some(exp) if exp > 0 && exp.saturating_mul(1000) < now + SEED_MIN_LIFE_MS);
            if !expired {
                fresh.push(s.clone());
            }
        }

        if !fresh.is_empty() {
            fresh
        } else if include_expired {
            all_non_dead
        } else {
            Vec::new()
        }
    }

    async fn store_seeds(&self, new_seeds: Vec<SeedEntry>) {
        let now = now_ms();
        let existing = self.pool.read().await.clone();
        let mut seen = HashSet::new();
        let mut fresh = Vec::new();
        let mut stale = Vec::new();

        for s in new_seeds.into_iter().chain(existing.into_iter()) {
            let uid = s.user_id.trim().to_string();
            let tok = s.user_token.trim().to_string();
            if uid.is_empty() || tok.is_empty() {
                continue;
            }
            let tail = if tok.len() > 6 { &tok[tok.len() - 6..] } else { &tok };
            let key = format!("{}|{}", uid, tail);
            if !seen.insert(key) {
                continue;
            }
            let normalized = SeedEntry {
                sn: s.sn.trim().to_lowercase(),
                user_id: uid,
                user_token: tok,
                customer: s.customer.map(|c| c.trim().to_string()),
                jwt_token: s.jwt_token.map(|j| j.trim().to_string()),
                exp: s.exp.filter(|e| *e > 0),
            };
            let is_stale = matches!(normalized.exp, Some(exp) if exp.saturating_mul(1000) < now + SEED_MIN_LIFE_MS);
            if is_stale {
                stale.push(normalized);
            } else {
                fresh.push(normalized);
            }
        }

        fresh.sort_by(|a, b| b.exp.unwrap_or(0).cmp(&a.exp.unwrap_or(0)));
        if fresh.len() > 24 {
            fresh[..24].shuffle(&mut rand::thread_rng());
        } else {
            fresh.shuffle(&mut rand::thread_rng());
        }

        let mut combined = if fresh.len() >= SEED_MAX {
            fresh
        } else {
            stale.shuffle(&mut rand::thread_rng());
            fresh.extend(stale);
            fresh
        };

        combined.truncate(SEED_MAX);

        *self.pool.write().await = combined.clone();
        *self.seeds_at.write().await = now;
        let payload = SeedFilePayload { at: now, seeds: combined };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = std::fs::write(self.seed_file(), json);
        }
    }

    async fn fetch_kino_seed(&self, dns: &DnsDoh) -> Result<Vec<SeedEntry>, String> {
        let bearer = self.kino_bearer.read().await.clone();
        if bearer.is_empty() {
            return Err("sin bearer".to_string());
        }
        let parsed = url::Url::parse(KINO_SEED_URL).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("x.xkplugins.site");
        let ip = dns.resolve_ip(host, false).await?;
        let client = dns.build_pinned_client(host, &ip, 443, 6000, true).await?;

        let resp = client
            .get(KINO_SEED_URL)
            .header("Authorization", format!("Bearer {}", bearer))
            .header("Content-Type", "application/json")
            .header("X-Plugin-Version", "3.1.1")
            .header("User-Agent", "okhttp/4.12.0")
            .send()
            .await
            .map_err(|e| format!("kino seed error: {}", e))?;

        if resp.status().as_u16() != 200 {
            return Err(format!("kino seed HTTP {}", resp.status().as_u16()));
        }
        let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let s = val.get("seed").ok_or_else(|| "kino seed invalido".to_string())?;
        let uid = s.get("userId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let tok = s.get("userToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if uid.is_empty() || tok.is_empty() {
            return Err("kino seed sin credenciales".to_string());
        }
        let exp = val
            .get("expires_at")
            .and_then(|v| v.as_u64())
            .map(|ms| ms / 1000)
            .unwrap_or_else(|| (now_ms() / 1000) + 28800);

        Ok(vec![SeedEntry {
            sn: s.get("sn").and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase(),
            user_id: uid,
            user_token: tok,
            customer: s.get("customer").and_then(|v| v.as_str()).map(|x| x.trim().to_string()),
            jwt_token: s.get("jwtToken").and_then(|v| v.as_str()).map(|x| x.trim().to_string()),
            exp: Some(exp),
        }])
    }

    async fn fetch_github_seeds(&self, dns: &DnsDoh) -> Result<Vec<SeedEntry>, String> {
        let full_url = format!("{}?_t={}", SEED_URL, now_ms());
        let parsed = url::Url::parse(&full_url).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("raw.githubusercontent.com");
        let ip = dns.resolve_ip(host, false).await?;
        let client = dns.build_pinned_client(host, &ip, 443, 6000, true).await?;

        let resp = client
            .get(&full_url)
            .header("User-Agent", "XuperTV/Windows")
            .send()
            .await
            .map_err(|e| format!("semillas error: {}", e))?;

        if resp.status().as_u16() != 200 {
            return Err(format!("semillas HTTP {}", resp.status().as_u16()));
        }

        let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let list_val = if let Some(arr) = val.get("seeds") {
            arr.clone()
        } else {
            val
        };
        let list: Vec<SeedEntry> =
            serde_json::from_value(list_val).map_err(|e| format!("lista de semillas invalida: {}", e))?;
        if list.is_empty() {
            return Err("lista de semillas vacia".to_string());
        }
        Ok(list)
    }

    pub async fn refresh_seeds(&self, dns: &DnsDoh) -> Result<bool, String> {
        let now = now_ms();
        let pool_len = self.pool.read().await.len();
        let seeds_at = *self.seeds_at.read().await;
        let last_fail = *self.last_seed_failure.read().await;

        if pool_len > 0 && seeds_at > 0 && now.saturating_sub(seeds_at) < SEED_REFRESH_COOLDOWN_MS {
            return Ok(false);
        }
        if last_fail > 0 && now.saturating_sub(last_fail) < SEED_FAILED_COOLDOWN_MS {
            return Ok(false);
        }

        match self.fetch_kino_seed(dns).await {
            Ok(seeds) if !seeds.is_empty() => {
                self.store_seeds(seeds).await;
                *self.last_seed_failure.write().await = 0;
                *self.last_seed_error.write().await = String::new();
                return Ok(true);
            }
            _ => {}
        }

        match self.fetch_github_seeds(dns).await {
            Ok(seeds) => {
                self.store_seeds(seeds).await;
                *self.last_seed_failure.write().await = 0;
                *self.last_seed_error.write().await = String::new();
                Ok(true)
            }
            Err(err) => {
                *self.last_seed_failure.write().await = now_ms();
                *self.last_seed_error.write().await = err.clone();
                Err(err)
            }
        }
    }

    pub async fn pick_seed(&self, tried: &HashSet<String>) -> Option<SeedEntry> {
        let mut candidates = self.usable_seeds_internal(false).await;
        if candidates.is_empty() {
            candidates = self.usable_seeds_internal(true).await;
        }
        if candidates.is_empty() && !self.pool.read().await.is_empty() {
            self.dead_seeds.write().await.clear();
            let _ = std::fs::remove_file(self.dead_file());
            candidates = self.usable_seeds_internal(true).await;
        }
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by(|a, b| b.exp.unwrap_or(0).cmp(&a.exp.unwrap_or(0)));
        let top_len = candidates.len().min(16);
        candidates[..top_len].shuffle(&mut rand::thread_rng());
        candidates
            .into_iter()
            .find(|s| !tried.contains(&Self::seed_identity(s)))
    }

    pub async fn adopt_seed(&self, seed: &SeedEntry) {
        let mut sess = self.session.write().await;
        sess.user_id = seed.user_id.trim().to_string();
        sess.user_token = seed.user_token.trim().to_string();
        sess.sn = seed.sn.trim().to_lowercase();
        sess.sn_token.clear();
        sess.ready = true;
        sess.seed = Some(seed.clone());
        sess.uses_seed = true;
        sess.is_shared = false;
        sess.at = now_ms();
        if sess.last_error.is_empty() {
            sess.last_error = "activación real no disponible: usando semilla".to_string();
        }
    }

    pub async fn rescue_seed(
        &self,
        dns: &DnsDoh,
        tried: &mut HashSet<String>,
    ) -> Result<SeedEntry, String> {
        let now = now_ms();
        let pool_len = self.pool.read().await.len();
        let seeds_at = *self.seeds_at.read().await;
        let usable_len = self.usable_seeds_internal(false).await.len();

        let fresh_enough = pool_len > 0
            && seeds_at > 0
            && now.saturating_sub(seeds_at) < SEED_POOL_FRESH_MS
            && usable_len >= SEED_LOW_POOL;

        if !fresh_enough {
            let _ = self.refresh_seeds(dns).await;
        }

        if let Some(seed) = self.pick_seed(tried).await {
            tried.insert(Self::seed_identity(&seed));
            self.adopt_seed(&seed).await;
            Ok(seed)
        } else {
            Err("sin semillas disponibles".to_string())
        }
    }

    pub async fn reset_identity_only(&self) {
        self.clear_stored_session().await;
        self.dead_seeds.write().await.clear();
        let _ = std::fs::remove_file(self.dead_file());
        let mut sess = self.session.write().await;
        *sess = SessionState::default();
    }

    pub async fn seed_status(&self) -> SeedStatus {
        let now = now_ms();
        let pool_usable = self.usable_seeds_internal(false).await.len();
        let total = self.pool.read().await.len();
        let fresh_at = *self.seeds_at.read().await;
        let sess = self.session.read().await;
        let dead_count = self
            .dead_seeds
            .read()
            .await
            .values()
            .filter(|t| now.saturating_sub(**t) < DEAD_SEED_MS)
            .count();
        let last_err = self.last_seed_error.read().await.clone();

        SeedStatus {
            pool: pool_usable,
            total,
            fresh_at,
            using_seed: sess.uses_seed,
            is_shared: sess.is_shared,
            dead: dead_count,
            url: SEED_URL,
            last_error: last_err,
        }
    }
}
