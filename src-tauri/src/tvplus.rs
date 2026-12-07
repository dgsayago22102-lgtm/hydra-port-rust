use crate::dns_doh::{now_ms, DnsDoh};
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

const FORCE_KEEP_MS: u64 = 600_000;

#[derive(Clone, Debug, Serialize)]
pub struct TvPlusResolved {
    pub url: String,
    pub headers: HashMap<String, String>,
    #[serde(rename = "isHls")]
    pub is_hls: bool,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    url: String,
    headers: HashMap<String, String>,
    expires_at: u64,
    at: u64,
}

#[derive(Clone)]
pub struct TvPlusClient {
    cache: Arc<RwLock<HashMap<String, CacheEntry>>>,
    dead_until: Arc<RwLock<HashMap<String, u64>>>,
    host_dead_until: Arc<RwLock<u64>>,
    last_error: Arc<RwLock<String>>,
}

impl Default for TvPlusClient {
    fn default() -> Self {
        Self::new()
    }
}

impl TvPlusClient {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            dead_until: Arc::new(RwLock::new(HashMap::new())),
            host_dead_until: Arc::new(RwLock::new(0)),
            last_error: Arc::new(RwLock::new(String::new())),
        }
    }

    fn page_for(code: &str) -> String {
        let map = [
            ("directvsports", "https://www.tvplusgratis.org/directv-sports-en-vivo.php"),
            ("directvsports2", "https://www.tvplusgratis.org/directv-sports-2-en-vivo.php"),
            ("directvsportsplus", "https://www.tvplusgratis.org/directv-sports-plus-en-vivo.php"),
            ("espn", "https://www.tvplusgratis.org/espn-en-vivo.php"),
            ("espn2", "https://www.tvplusgratis.org/espn-2-en-vivo.php"),
            ("espn3", "https://www.tvplusgratis.org/espn-3-en-vivo.php"),
            ("espn4", "https://www.tvplusgratis.org/espn-4-en-vivo.php"),
            ("espn5", "https://www.tvplusgratis.org/espn-5-en-vivo.php"),
            ("espn6", "https://www.tvplusgratis.org/espn-6-en-vivo.php"),
            ("espn7", "https://www.tvplusgratis.org/espn-7-en-vivo.php"),
            ("espnpremiumlat", "https://www.tvplusgratis.org/espn-premium-en-vivo.php"),
            ("espnmexico", "https://www.tvplusgratis.org/espn-mexico-en-vivo.php"),
            ("espn2mexico", "https://www.tvplusgratis.org/espn-2-mexico-en-vivo.php"),
            ("espn3mexico", "https://www.tvplusgratis.org/espn-3-mexico-en-vivo.php"),
            ("espn4mexico", "https://www.tvplusgratis.org/espn-4-mexico-en-vivo.php"),
            ("espn5mexico", "https://www.tvplusgratis.org/espn-5-mexico-en-vivo.php"),
            ("tycsports", "https://www.tvplusgratis.org/tyc-sports-en-vivo.php"),
            ("tudn", "https://www.tvplusgratis.org/tudn-en-vivo.php"),
            ("skysportslaliga", "https://www.tvplusgratis.org/sky-sports-la-liga-en-vivo.php"),
            ("movistarligadecampeones", "https://www.tvplusgratis.org/movistar-liga-campeones-en-vivo.php"),
            ("foxsports", "https://www.tvplusgratis.org/fox-sports-en-vivo.php"),
            ("liga1", "https://www.tvplusgratis.org/liga-1-en-vivo.php"),
            ("liga1max", "https://www.tvplusgratis.org/liga-1-max-en-vivo.php"),
            ("aztecadeportes", "https://www.tvplusgratis.org/azteca-deportes-en-vivo.php"),
            ("beinsportsxtra", "https://www.tvplusgratis.org/bein-sports-xtra-en-vivo.php"),
        ];
        for (k, v) in map {
            if k == code {
                return v.to_string();
            }
        }
        format!("https://www.tvplusgratis.org/{}-en-vivo.php", code)
    }

    fn decode_html(s: &str) -> String {
        s.replace("\\x2F", "/")
            .replace("\\/", "/")
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
    }

    fn find_playlist(text: &str) -> Option<String> {
        let re = Regex::new(
            r#"https?://[^\s'"<>`\\]*/playlist/[0-9]+/index\.m3u8\?token=[a-zA-Z0-9_-]+"#,
        )
        .ok()?;
        re.find(text).map(|m| m.as_str().to_string())
    }

    fn find_stream_bridge(text: &str) -> Option<String> {
        let re = Regex::new(r#"https?://[^\s'"<>`\\]*/stream\.php\?[^\s'"<>`\\]+"#).ok()?;
        re.find(text).map(|m| m.as_str().to_string())
    }

    fn expiry_from_token(manifest_url: &str) -> u64 {
        let Some(pos) = manifest_url.find("token=") else {
            return 0;
        };
        let rest = &manifest_url[pos + 6..];
        let tok = rest.split('&').next().unwrap_or("");
        for part in tok.split('-') {
            if let Ok(n) = part.parse::<u64>() {
                if n > 1_000_000_000 && n < 4_000_000_000 {
                    return n * 1000;
                }
            }
        }
        0
    }

    async fn http_get(
        dns: &DnsDoh,
        target_url: &str,
        referer: &str,
        timeout_ms: u64,
    ) -> Result<(u16, String), String> {
        let parsed = url::Url::parse(target_url).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("").to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
        let ip = if !host.is_empty() && !crate::dns_doh::is_ipv4(&host) {
            dns.resolve_ip(&host, true).await.unwrap_or_else(|_| host.clone())
        } else {
            host.clone()
        };

        let client = dns
            .build_pinned_client(&host, &ip, port, timeout_ms, true)
            .await?;
        let mut req = client
            .get(target_url)
            .header("User-Agent", "Mozilla/5.0")
            .header("Accept", "text/html,*/*");
        if !referer.is_empty() {
            req = req.header("Referer", referer);
        }
        let resp = req.send().await.map_err(|e| format!("{} ({})", host, e))?;
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|e| e.to_string())?;
        Ok((status, body))
    }

    pub async fn resolve(
        &self,
        dns: &DnsDoh,
        canal_code: &str,
        force: bool,
    ) -> Result<TvPlusResolved, String> {
        let norm_code = canal_code
            .trim()
            .trim_start_matches("tvplus:")
            .trim_start_matches("TVPLUS:")
            .to_lowercase();
        let now = now_ms();

        if let Some(hit) = self.cache.read().await.get(&norm_code).cloned() {
            if now < hit.expires_at && (!force || now.saturating_sub(hit.at) < FORCE_KEEP_MS) {
                return Ok(TvPlusResolved {
                    url: hit.url,
                    headers: hit.headers,
                    is_hls: true,
                });
            }
        }

        if !force && now < *self.host_dead_until.read().await {
            return Err("Fuente TvPlus temporalmente fuera de linea".to_string());
        }
        if !force {
            if let Some(until) = self.dead_until.read().await.get(&norm_code).copied() {
                if now < until {
                    return Err(format!(
                        "Senal TvPlus no disponible en la fuente ({}); se reintenta en 1 minuto",
                        norm_code
                    ));
                }
            }
        }

        let page_url = Self::page_for(&norm_code);
        let prefixes = ["live", "live2", "live3", "live4"];
        let mut last_err = String::new();

        for prefix in prefixes {
            let bridge_url = format!(
                "https://www.tvplusgratis.org/{}/core.php?canal={}",
                prefix, norm_code
            );
            let Ok((status, bridge_body)) = Self::http_get(dns, &bridge_url, &page_url, 3500).await else {
                last_err = "bridge timeout/error".to_string();
                continue;
            };
            if status != 200 || bridge_body.is_empty() {
                last_err = format!("bridge HTTP {}", status);
                continue;
            }

            let decoded = Self::decode_html(&bridge_body);
            if let Some(direct) = Self::find_playlist(&decoded) {
                return Ok(self.store(&norm_code, direct, &bridge_url).await);
            }
            let Some(stream_url) = Self::find_stream_bridge(&decoded) else {
                last_err = "sin stream.php".to_string();
                continue;
            };
            let Ok((st2, stream_body)) = Self::http_get(dns, &stream_url, &page_url, 6000).await else {
                last_err = "stream.php error".to_string();
                continue;
            };
            if st2 != 200 || stream_body.is_empty() {
                last_err = format!("stream.php HTTP {}", st2);
                continue;
            }
            let Some(manifest_url) = Self::find_playlist(&Self::decode_html(&stream_body)) else {
                last_err = "sin playlist".to_string();
                continue;
            };
            match Self::http_get(dns, &manifest_url, &stream_url, 6000).await {
                Ok((st3, m_body)) if st3 == 200 && m_body.to_uppercase().contains("#EXTM3U") => {
                    return Ok(self.store(&norm_code, manifest_url, &stream_url).await);
                }
                Ok((st3, _)) => last_err = format!("manifiesto HTTP {}", st3),
                Err(e) => last_err = e,
            }
        }

        let msg = format!("Senal TvPlus no disponible ({}) [{}]", norm_code, last_err);
        *self.last_error.write().await = msg.chars().take(160).collect();
        self.dead_until
            .write()
            .await
            .insert(norm_code, now_ms() + 60_000);
        Err(msg)
    }

    async fn store(&self, code: &str, manifest_url: String, referer: &str) -> TvPlusResolved {
        let now = now_ms();
        let exp = Self::expiry_from_token(&manifest_url);
        let expires_at = if exp > now {
            exp.saturating_sub(60_000)
        } else {
            now + 45 * 60_000
        };
        let mut headers = HashMap::new();
        headers.insert("User-Agent".to_string(), "Mozilla/5.0".to_string());
        headers.insert("Referer".to_string(), referer.to_string());
        self.cache.write().await.insert(
            code.to_string(),
            CacheEntry {
                url: manifest_url.clone(),
                headers: headers.clone(),
                expires_at,
                at: now,
            },
        );
        TvPlusResolved {
            url: manifest_url,
            headers,
            is_hls: true,
        }
    }
}
