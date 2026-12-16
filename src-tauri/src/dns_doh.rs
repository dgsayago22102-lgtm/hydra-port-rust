use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;
use tokio::sync::RwLock;

const CACHE_MS: u64 = 600_000;
const SYSTEM_CACHE_MS: u64 = 60_000;
const STATIC_CACHE_MS: u64 = 90_000;
const DOH_TIMEOUT_MS: u64 = 5_000;
const PROBE_TIMEOUT_MS: u64 = 4_000;
const PROVIDER_COOLDOWN_MS: u64 = 45_000;

#[derive(Clone, Copy, Debug)]
pub struct DohProvider {
    pub ip: &'static str,
    pub sni: &'static str,
    pub path: &'static str,
}

pub const PROVIDERS: &[DohProvider] = &[
    DohProvider { ip: "1.1.1.1", sni: "cloudflare-dns.com", path: "/dns-query" },
    DohProvider { ip: "1.0.0.1", sni: "cloudflare-dns.com", path: "/dns-query" },
    DohProvider { ip: "1.1.1.2", sni: "security.cloudflare-dns.com", path: "/dns-query" },
    DohProvider { ip: "1.0.0.2", sni: "security.cloudflare-dns.com", path: "/dns-query" },
    DohProvider { ip: "8.8.8.8", sni: "dns.google", path: "/resolve" },
    DohProvider { ip: "8.8.4.4", sni: "dns.google", path: "/resolve" },
    DohProvider { ip: "94.140.14.14", sni: "dns.adguard-dns.com", path: "/resolve" },
    DohProvider { ip: "94.140.15.15", sni: "dns.adguard-dns.com", path: "/resolve" },
    DohProvider { ip: "94.140.14.140", sni: "unfiltered.adguard-dns.com", path: "/resolve" },
    DohProvider { ip: "94.140.14.141", sni: "unfiltered.adguard-dns.com", path: "/resolve" },
    DohProvider { ip: "223.5.5.5", sni: "dns.alidns.com", path: "/resolve" },
    DohProvider { ip: "223.6.6.6", sni: "dns.alidns.com", path: "/resolve" },
    DohProvider { ip: "185.222.222.222", sni: "doh.dns.sb", path: "/dns-query" },
    DohProvider { ip: "45.11.45.11", sni: "doh.dns.sb", path: "/dns-query" },
    DohProvider { ip: "45.90.28.0", sni: "dns.nextdns.io", path: "/dns-query" },
    DohProvider { ip: "45.90.30.0", sni: "dns.nextdns.io", path: "/dns-query" },
    DohProvider { ip: "193.110.81.0", sni: "dns0.eu", path: "/dns-query" },
    DohProvider { ip: "185.253.5.0", sni: "dns0.eu", path: "/dns-query" },
    DohProvider { ip: "76.76.2.0", sni: "freedns.controld.com", path: "/p0/dns-query" },
    DohProvider { ip: "116.202.176.26", sni: "doh.libredns.gr", path: "/dns-query" },
];

pub fn static_bootstrap(host: &str) -> Option<Vec<String>> {
    let list: &[&str] = match host {
        "mptec.dhkrxuzcy.com" => &["104.21.83.57", "172.67.214.241"],
        "ftmrmy.jdfey0cd.com" => &["104.21.77.97", "172.67.206.119"],
        "fuxok.nguvmqhpk.com" => &["104.21.1.145", "172.67.129.108"],
        "eajmnp.hcgv1dt8.com" => &["172.67.215.237", "104.21.16.208"],
        "hinumz.a878kkoyc.com" => &["172.67.140.134", "104.21.94.218"],
        "krdwvd.swcaw7qx.com" => &["172.67.139.240", "104.21.65.29"],
        "osuhk.m3x8o50te.com" => &["172.67.164.28", "104.21.65.148"],
        "oogoy.f30c96w8.com" => &["104.21.36.120", "172.67.193.253"],
        _ => return None,
    };
    Some(list.iter().map(|s| (*s).to_string()).collect())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn is_ipv4(s: &str) -> bool {
    s.parse::<Ipv4Addr>().is_ok()
}

pub fn is_routable_ipv4(s: &str) -> bool {
    match s.parse::<Ipv4Addr>() {
        Ok(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
        }
        Err(_) => false,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ResolveResult {
    pub host: String,
    pub ips: Vec<String>,
    pub source: String,
    pub at: u64,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    ips: Vec<String>,
    at: u64,
    ttl: u64,
    source: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct DnsSummaryEntry {
    pub host: String,
    pub ips: Vec<String>,
    pub source: String,
    #[serde(rename = "ageMs")]
    pub age_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ClientPoolKey {
    connect_sni: String,
    ip: String,
    port: u16,
    timeout_ms: u64,
    follow_redirects: bool,
    streaming: bool,
}

#[derive(Clone)]
pub struct DnsDoh {
    cache: Arc<RwLock<HashMap<String, CacheEntry>>>,
    dial_index: Arc<RwLock<HashMap<String, usize>>>,
    provider_down: Arc<RwLock<HashMap<String, u64>>>,
    mode: Arc<RwLock<String>>,
    client_pool: Arc<RwLock<HashMap<ClientPoolKey, reqwest::Client>>>,
}

impl Default for DnsDoh {
    fn default() -> Self {
        Self::new()
    }
}

impl DnsDoh {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            dial_index: Arc::new(RwLock::new(HashMap::new())),
            provider_down: Arc::new(RwLock::new(HashMap::new())),
            mode: Arc::new(RwLock::new("auto".to_string())),
            client_pool: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn set_mode(&self, m: &str) -> String {
        let next = match m {
            "doh" | "system" => m.to_string(),
            _ => "auto".to_string(),
        };
        *self.mode.write().await = next.clone();
        next
    }

    pub async fn clear_cache(&self, host: Option<&str>) {
        let mut cache = self.cache.write().await;
        if let Some(h) = host {
            cache.remove(h);
            self.client_pool
                .write()
                .await
                .retain(|k, _| !k.connect_sni.eq_ignore_ascii_case(h));
        } else {
            cache.clear();
            self.dial_index.write().await.clear();
            self.client_pool.write().await.clear();
        }
    }

    pub async fn cached(&self, host: &str) -> Option<ResolveResult> {
        let cache = self.cache.read().await;
        let entry = cache.get(host)?;
        if now_ms().saturating_sub(entry.at) > entry.ttl {
            return None;
        }
        Some(ResolveResult {
            host: host.to_string(),
            ips: entry.ips.clone(),
            source: entry.source.clone(),
            at: entry.at,
        })
    }

    async fn keep(&self, host: &str, ips: Vec<String>, source: &str, ttl: u64) -> ResolveResult {
        let mut unique = Vec::new();
        for ip in ips {
            if !ip.is_empty() && !unique.contains(&ip) {
                unique.push(ip);
            }
        }
        let at = now_ms();
        let entry = CacheEntry {
            ips: unique.clone(),
            at,
            ttl,
            source: source.to_string(),
        };
        self.cache.write().await.insert(host.to_string(), entry);
        ResolveResult {
            host: host.to_string(),
            ips: unique,
            source: source.to_string(),
            at,
        }
    }

    pub async fn dial(&self, host: &str, ips: &[String]) -> String {
        if ips.is_empty() {
            return String::new();
        }
        if ips.len() == 1 {
            return ips[0].clone();
        }
        let mut idx_map = self.dial_index.write().await;
        let next = idx_map.get(host).copied().unwrap_or(0).wrapping_add(1) % ips.len();
        idx_map.insert(host.to_string(), next);
        ips[next].clone()
    }

    async fn query_single_provider(
        host: String,
        provider: DohProvider,
        provider_down: Arc<RwLock<HashMap<String, u64>>>,
    ) -> Result<Vec<String>, String> {
        let ip: Ipv4Addr = provider
            .ip
            .parse()
            .map_err(|_| format!("IP DoH invalida: {}", provider.ip))?;

        let client = reqwest::Client::builder()
            .http1_only()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_millis(DOH_TIMEOUT_MS))
            .resolve(provider.sni, SocketAddr::new(IpAddr::V4(ip), 443))
            .build()
            .map_err(|e| format!("DoH client error: {}", e))?;

        let url = format!(
            "https://{}{}?name={}&type=A",
            provider.sni,
            provider.path,
            url::form_urlencoded::byte_serialize(host.as_bytes()).collect::<String>()
        );

        let resp = client
            .get(&url)
            .header("Accept", "application/dns-json")
            .header("User-Agent", "XuperTV/Windows")
            .send()
            .await
            .map_err(|e| {
                let down = provider_down.clone();
                let pip = provider.ip.to_string();
                tokio::spawn(async move {
                    down.write().await.insert(pip, now_ms() + PROVIDER_COOLDOWN_MS);
                });
                format!("DoH {}: {}", provider.ip, e)
            })?;

        let status = resp.status().as_u16();
        if status != 200 {
            let soft = (400..500).contains(&status) && status != 429;
            if !soft {
                provider_down
                    .write()
                    .await
                    .insert(provider.ip.to_string(), now_ms() + PROVIDER_COOLDOWN_MS);
            }
            return Err(format!("DoH {}: HTTP {}", provider.ip, status));
        }

        let json: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| format!("DoH {}: respuesta no JSON", provider.ip))?;

        let mut ips = Vec::new();
        if let Some(answers) = json.get("Answer").and_then(|v| v.as_array()) {
            for ans in answers {
                let rtype = ans.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
                let data = ans.get("data").and_then(|v| v.as_str()).unwrap_or("");
                if rtype == 1 && is_routable_ipv4(data) {
                    ips.push(data.to_string());
                }
            }
        }

        if ips.is_empty() {
            return Err(format!("DoH {}: sin registros A", provider.ip));
        }

        provider_down.write().await.remove(provider.ip);
        Ok(ips)
    }

    pub async fn query_doh(&self, host: &str) -> Result<Vec<String>, String> {
        let now = now_ms();
        let down = self.provider_down.read().await;
        let ready: Vec<DohProvider> = PROVIDERS
            .iter()
            .copied()
            .filter(|p| now >= down.get(p.ip).copied().unwrap_or(0))
            .collect();
        drop(down);

        if ready.is_empty() {
            return Err("DoH en cuarentena en esta red".to_string());
        }

        let first_wave = &ready[..ready.len().min(6)];
        let mut futures: Vec<_> = first_wave
            .iter()
            .copied()
            .map(|p| Box::pin(Self::query_single_provider(host.to_string(), p, self.provider_down.clone())))
            .collect();

        let mut errors = Vec::new();
        while !futures.is_empty() {
            let (res, _idx, remaining) = futures_util::future::select_all(futures).await;
            futures = remaining;
            match res {
                Ok(ips) if !ips.is_empty() => return Ok(ips),
                Ok(_) => {}
                Err(err) => errors.push(err),
            }
        }

        if ready.len() > 6 {
            let mut second_wave: Vec<_> = ready[6..]
                .iter()
                .copied()
                .map(|p| Box::pin(Self::query_single_provider(host.to_string(), p, self.provider_down.clone())))
                .collect();
            while !second_wave.is_empty() {
                let (res, _idx, remaining) = futures_util::future::select_all(second_wave).await;
                second_wave = remaining;
                match res {
                    Ok(ips) if !ips.is_empty() => return Ok(ips),
                    Ok(_) => {}
                    Err(err) => errors.push(err),
                }
            }
        }

        Err(errors.join(" | "))
    }

    pub async fn system_lookup(&self, host: &str) -> Result<Vec<String>, String> {
        let addr_str = format!("{}:443", host);
        let addrs = tokio::time::timeout(
            Duration::from_millis(2500),
            tokio::net::lookup_host(&addr_str),
        )
        .await
        .map_err(|_| "DNS del sistema: tiempo agotado".to_string())?
        .map_err(|e| format!("DNS del sistema: {}", e))?;

        let mut ips = Vec::new();
        for addr in addrs {
            if let IpAddr::V4(v4) = addr.ip() {
                let s = v4.to_string();
                if is_routable_ipv4(&s) && !ips.contains(&s) {
                    ips.push(s);
                }
            }
        }
        if ips.is_empty() {
            Err("DNS del sistema: sin respuesta IPv4".to_string())
        } else {
            Ok(ips)
        }
    }

    pub async fn resolve(
        &self,
        host: &str,
        prefer_doh: bool,
        doh_only: bool,
    ) -> Result<ResolveResult, String> {
        let host = host.trim();
        if host.is_empty() {
            return Err("host vacio".to_string());
        }
        if is_ipv4(host) {
            return Ok(ResolveResult {
                host: host.to_string(),
                ips: vec![host.to_string()],
                source: "ip".to_string(),
                at: now_ms(),
            });
        }

        if let Some(hit) = self.cached(host).await {
            if !(prefer_doh && hit.source == "system") {
                return Ok(hit);
            }
        }

        let current_mode = self.mode.read().await.clone();
        if current_mode != "system" || doh_only {
            match self.query_doh(host).await {
                Ok(ips) if !ips.is_empty() => {
                    return Ok(self.keep(host, ips, "doh", CACHE_MS).await);
                }
                Err(doh_err) => {
                    if let Some(sb) = static_bootstrap(host) {
                        return Ok(self.keep(host, sb, "static", STATIC_CACHE_MS).await);
                    }
                    if current_mode == "doh" || doh_only {
                        return Err(doh_err);
                    }
                    match self.system_lookup(host).await {
                        Ok(sys_ips) => {
                            return Ok(self.keep(host, sys_ips, "system", SYSTEM_CACHE_MS).await);
                        }
                        Err(_) => return Err(doh_err),
                    }
                }
                Ok(_) => {}
            }
        }

        if let Some(sb) = static_bootstrap(host) {
            return Ok(self.keep(host, sb, "static", STATIC_CACHE_MS).await);
        }
        let sys_ips = self.system_lookup(host).await?;
        Ok(self.keep(host, sys_ips, "system", SYSTEM_CACHE_MS).await)
    }

    pub async fn resolve_ip(
        &self,
        host: &str,
        prefer_doh: bool,
    ) -> Result<String, String> {
        let res = self.resolve(host, prefer_doh, false).await?;
        let ip = self.dial(host, &res.ips).await;
        if ip.is_empty() {
            Err(format!("sin IP para {}", host))
        } else {
            Ok(ip)
        }
    }

    pub async fn build_pinned_client(
        &self,
        connect_sni: &str,
        ip: &str,
        port: u16,
        timeout_ms: u64,
        follow_redirects: bool,
    ) -> Result<reqwest::Client, String> {
        let key = ClientPoolKey {
            connect_sni: connect_sni.to_string(),
            ip: ip.to_string(),
            port,
            timeout_ms,
            follow_redirects,
            streaming: false,
        };
        if let Some(existing) = self.client_pool.read().await.get(&key).cloned() {
            return Ok(existing);
        }

        let mut builder = reqwest::Client::builder()
            .http1_only()
            .danger_accept_invalid_certs(true)
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .timeout(Duration::from_millis(timeout_ms));

        if !follow_redirects {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }

        if let Ok(v4) = ip.parse::<Ipv4Addr>() {
            builder = builder.resolve(connect_sni, SocketAddr::new(IpAddr::V4(v4), port));
        }

        let client = builder
            .build()
            .map_err(|e| format!("Error creando cliente HTTP: {}", e))?;

        let mut pool = self.client_pool.write().await;
        if pool.len() >= 128 {
            pool.clear();
        }
        pool.insert(key, client.clone());
        Ok(client)
    }

    pub async fn build_streaming_client(
        &self,
        connect_sni: &str,
        ip: &str,
        port: u16,
        connect_timeout_ms: u64,
        follow_redirects: bool,
    ) -> Result<reqwest::Client, String> {
        let key = ClientPoolKey {
            connect_sni: connect_sni.to_string(),
            ip: ip.to_string(),
            port,
            timeout_ms: connect_timeout_ms,
            follow_redirects,
            streaming: true,
        };
        if let Some(existing) = self.client_pool.read().await.get(&key).cloned() {
            return Ok(existing);
        }

        let mut builder = reqwest::Client::builder()
            .http1_only()
            .danger_accept_invalid_certs(true)
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_millis(connect_timeout_ms));

        if !follow_redirects {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }

        if let Ok(v4) = ip.parse::<Ipv4Addr>() {
            builder = builder.resolve(connect_sni, SocketAddr::new(IpAddr::V4(v4), port));
        }

        let client = builder
            .build()
            .map_err(|e| format!("Error creando cliente streaming HTTP: {}", e))?;

        let mut pool = self.client_pool.write().await;
        if pool.len() >= 128 {
            pool.clear();
        }
        pool.insert(key, client.clone());
        Ok(client)
    }

    pub async fn probe_tcp(&self, ip: &str, port: u16) -> Result<u64, String> {
        let start = now_ms();
        let addr = format!("{}:{}", ip, port);
        match tokio::time::timeout(
            Duration::from_millis(PROBE_TIMEOUT_MS),
            TcpStream::connect(&addr),
        )
        .await
        {
            Ok(Ok(_stream)) => Ok(now_ms().saturating_sub(start)),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("tiempo agotado".to_string()),
        }
    }

    pub async fn summary(&self) -> Vec<DnsSummaryEntry> {
        let now = now_ms();
        let cache = self.cache.read().await;
        cache
            .iter()
            .map(|(k, v)| DnsSummaryEntry {
                host: k.clone(),
                ips: v.ips.clone(),
                source: v.source.clone(),
                age_ms: now.saturating_sub(v.at),
            })
            .collect()
    }
}
