use crate::dns_doh::{is_ipv4, now_ms, DnsDoh};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;

const BASE_API: &str = "https://lamovie.org/wp-api/v1";
const UPLOADS_BASE: &str = "https://lamovie.org/wp-content/uploads";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";
const CACHE_TTL_MS: u64 = 300_000;

#[derive(Clone)]
pub struct MovieZoneClient {
    cache: Arc<RwLock<HashMap<String, (u64, Value)>>>,
    item_cache: Arc<RwLock<HashMap<String, Value>>>,
}

impl Default for MovieZoneClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MovieZoneClient {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            item_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn is_moviezone_id(id: &str) -> bool {
        id.starts_with("mz_")
    }

    async fn get_cache(&self, key: &str) -> Option<Value> {
        let guard = self.cache.read().await;
        let (at, val) = guard.get(key)?;
        if now_ms().saturating_sub(*at) < CACHE_TTL_MS {
            Some(val.clone())
        } else {
            None
        }
    }

    async fn set_cache(&self, key: String, val: Value) {
        self.cache.write().await.insert(key, (now_ms(), val));
    }

    async fn remember_items(&self, items: &[Value]) {
        let mut guard = self.item_cache.write().await;
        if guard.len() > 400 {
            guard.clear();
        }
        for item in items {
            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                if !id.is_empty() {
                    guard.insert(id.to_string(), item.clone());
                }
            }
        }
    }

    fn decode_entities(s: &str) -> String {
        s.replace("&amp;", "&")
            .replace("&#038;", "&")
            .replace("&#38;", "&")
            .replace("&quot;", "\"")
            .replace("&#039;", "'")
            .replace("&#39;", "'")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
    }

    fn origin_of(raw_url: &str) -> String {
        if let Ok(u) = url::Url::parse(raw_url) {
            if let Some(host) = u.host_str() {
                return match u.port() {
                    Some(p) => format!("{}://{}:{}", u.scheme(), host, p),
                    None => format!("{}://{}", u.scheme(), host),
                };
            }
        }
        "https://vimeos.net".to_string()
    }

    async fn build_client_for_url(dns: &DnsDoh, target_url: &str) -> Result<reqwest::Client, String> {
        let parsed = url::Url::parse(target_url).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("").to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
        let ip = if !host.is_empty() && !is_ipv4(&host) {
            dns.resolve_ip(&host, false).await.unwrap_or_else(|_| host.clone())
        } else {
            host.clone()
        };
        dns.build_pinned_client(&host, &ip, port, 12_000, true).await
    }

    async fn fetch_text_with_cookies(
        dns: &DnsDoh,
        target_url: &str,
        referer: Option<&str>,
    ) -> Result<(String, String), String> {
        let client = Self::build_client_for_url(dns, target_url).await?;
        let mut req = client
            .get(target_url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "text/html,application/json,*/*")
            .header("Accept-Language", "es-ES,es;q=0.9,en;q=0.8");
        if let Some(r) = referer {
            req = req.header("Referer", r);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} en {}", resp.status().as_u16(), target_url));
        }
        let mut cookies = Vec::new();
        for hv in resp.headers().get_all(reqwest::header::SET_COOKIE).iter() {
            if let Ok(s) = hv.to_str() {
                if let Some(pair) = s.split(';').next() {
                    let trimmed = pair.trim();
                    if !trimmed.is_empty() && trimmed.contains('=') {
                        cookies.push(trimmed.to_string());
                    }
                }
            }
        }
        let body = resp.text().await.map_err(|e| e.to_string())?;
        Ok((body, cookies.join("; ")))
    }

    async fn post_form(
        dns: &DnsDoh,
        target_url: &str,
        form_body: String,
        referer: &str,
        origin: &str,
        cookie: &str,
    ) -> Result<String, String> {
        let client = Self::build_client_for_url(dns, target_url).await?;
        let mut req = client
            .post(target_url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "text/html,application/xhtml+xml,*/*")
            .header("Accept-Language", "es-ES,es;q=0.9,en;q=0.8")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Referer", referer)
            .header("Origin", origin);
        if !cookie.is_empty() {
            req = req.header("Cookie", cookie);
        }
        let resp = req.body(form_body).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} en POST {}", resp.status().as_u16(), target_url));
        }
        resp.text().await.map_err(|e| e.to_string())
    }

    async fn fetch_text(dns: &DnsDoh, target_url: &str, referer: Option<&str>) -> Result<String, String> {
        let (body, _) = Self::fetch_text_with_cookies(dns, target_url, referer).await?;
        Ok(body)
    }

    async fn fetch_json(dns: &DnsDoh, target_url: &str) -> Result<Value, String> {
        let text = Self::fetch_text(dns, target_url, None).await?;
        serde_json::from_str(&text).map_err(|_| format!("JSON invalido de {}", target_url))
    }

    fn resolve_image_url(img: &str) -> String {
        let t = img.trim();
        if t.is_empty() {
            return String::new();
        }
        if t.starts_with("http://") || t.starts_with("https://") {
            return t.to_string();
        }
        if t.starts_with('/') {
            format!("{}{}", UPLOADS_BASE, t)
        } else {
            format!("{}/{}", UPLOADS_BASE, t)
        }
    }

    fn to_catalog_item(post: &Value, fallback_category: &str, fallback_row: &str) -> Option<Value> {
        let obj = post.as_object()?;
        let post_id = obj.get("_id").and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })?;
        let post_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let is_series = matches!(post_type, "tvshows" | "animes" | "novels" | "wwe");
        let is_collection = post_type == "collections";
        let kind = if is_series || is_collection { "serie" } else { "película" };
        let item_type = if is_series || is_collection { "teleplay" } else { "movie" };
        let id = format!(
            "mz_{}_{}",
            if post_type.is_empty() {
                if is_series { "tvshows" } else { "movies" }
            } else {
                post_type
            },
            post_id
        );

        let title = obj
            .get("title")
            .or_else(|| obj.get("original_title"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut year = "—".to_string();
        if let Some(rd) = obj.get("release_date").and_then(|v| v.as_str()) {
            if rd.len() >= 4 {
                if let Ok(y) = rd[..4].parse::<u32>() {
                    if (1901..2100).contains(&y) {
                        year = y.to_string();
                    }
                }
            }
        }

        let mut poster = String::new();
        let mut backdrop = String::new();
        if let Some(arr) = obj.get("images").and_then(|v| v.as_array()) {
            if let Some(first) = arr.first() {
                poster = Self::resolve_image_url(first.get("poster").and_then(|v| v.as_str()).unwrap_or(""));
                backdrop = Self::resolve_image_url(first.get("backdrop").and_then(|v| v.as_str()).unwrap_or(""));
            }
        } else if let Some(img_obj) = obj.get("images").and_then(|v| v.as_object()) {
            poster = Self::resolve_image_url(img_obj.get("poster").and_then(|v| v.as_str()).unwrap_or(""));
            backdrop = Self::resolve_image_url(img_obj.get("backdrop").and_then(|v| v.as_str()).unwrap_or(""));
        }

        let score = obj
            .get("rating")
            .or_else(|| obj.get("community_rating"))
            .map(|v| v.to_string().trim_matches('"').to_string())
            .unwrap_or_else(|| "—".to_string());

        let duration = obj
            .get("runtime")
            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .filter(|r| *r > 0.0)
            .map(|r| format!("{} min", r.round() as u64))
            .unwrap_or_default();

        Some(json!({
            "id": id,
            "title": title,
            "name": title,
            "category": if fallback_category.is_empty() { if is_series { "series" } else { "movies" } } else { fallback_category },
            "kind": kind,
            "score": score,
            "year": year,
            "duration": duration,
            "genres": [],
            "director": "",
            "actors": "",
            "synopsis": obj.get("overview").and_then(|v| v.as_str()).unwrap_or(""),
            "poster": poster,
            "landscape": if backdrop.is_empty() { &poster } else { &backdrop },
            "backdrop": if backdrop.is_empty() { &poster } else { &backdrop },
            "type": item_type,
            "alias": obj.get("original_title").and_then(|v| v.as_str()).unwrap_or(""),
            "country": "",
            "releaseDate": obj.get("release_date").and_then(|v| v.as_str()).unwrap_or(""),
            "tagline": obj.get("tagline").and_then(|v| v.as_str()).unwrap_or(""),
            "volumeCount": if is_series { 1 } else { 0 },
            "updateCount": 0,
            "moreAudio": 0,
            "moreSubtitle": 0,
            "row": if fallback_row.is_empty() { if is_series { "MovieZone · Series" } else { "MovieZone · Películas" } } else { fallback_row },
            "streamUrl": "",
            "source": "moviezone",
            "portal": false
        }))
    }

    pub async fn home(&self, dns: &DnsDoh, root: &str, page_num: u32) -> Result<Value, String> {
        let cat = root.to_lowercase();
        let page = page_num.max(1);
        let (post_type, row_title) = match cat.as_str() {
            "series" => ("tvshows", "Series de TV"),
            "anime" => ("animes", "Anime"),
            "kids" => ("movies", "Animación y Familia"),
            "featured" => ("movies", "Novedades y Estrenos"),
            _ => ("movies", "Películas"),
        };
        let key = format!("home:{}:{}", cat, page);
        if let Some(hit) = self.get_cache(&key).await {
            if let Some(arr) = hit.as_array() {
                self.remember_items(arr).await;
            }
            return Ok(json!({ "root": cat, "pageNum": page, "items": hit, "cached": true }));
        }
        let u = format!(
            "{}/listing/movies?page={}&orderBy=ID&order=desc&postType={}&postsPerPage=40",
            BASE_API, page, post_type
        );
        let res = Self::fetch_json(dns, &u).await?;
        let posts = res
            .pointer("/data/posts")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let items: Vec<Value> = posts
            .iter()
            .filter_map(|p| Self::to_catalog_item(p, &cat, row_title))
            .collect();
        self.remember_items(&items).await;
        self.set_cache(key, Value::Array(items.clone())).await;
        Ok(json!({ "root": cat, "pageNum": page, "items": items, "cached": false }))
    }

    pub async fn search(&self, dns: &DnsDoh, query: &str, page_num: u32) -> Result<Value, String> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(json!({ "items": [] }));
        }
        let page = page_num.max(1);
        let key = format!("search:{}:{}", q.to_lowercase(), page);
        if let Some(hit) = self.get_cache(&key).await {
            if let Some(arr) = hit.as_array() {
                self.remember_items(arr).await;
            }
            return Ok(json!({ "items": hit, "cached": true }));
        }
        let enc: String = url::form_urlencoded::byte_serialize(q.as_bytes()).collect();
        let movie_u = format!("{}/search?q={}&postType=movies", BASE_API, enc);
        let series_u = format!("{}/search?q={}&postType=tvshows", BASE_API, enc);

        let (m_res, s_res) = tokio::join!(
            Self::fetch_json(dns, &movie_u),
            Self::fetch_json(dns, &series_u)
        );

        let mut all_posts = Vec::new();
        if let Ok(v) = m_res {
            if let Some(arr) = v.pointer("/data/posts").and_then(|x| x.as_array()) {
                all_posts.extend(arr.clone());
            }
        }
        if let Ok(v) = s_res {
            if let Some(arr) = v.pointer("/data/posts").and_then(|x| x.as_array()) {
                all_posts.extend(arr.clone());
            }
        }

        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for p in all_posts {
            let pid = p.get("_id").map(|x| x.to_string()).unwrap_or_default();
            if pid.is_empty() || !seen.insert(pid) {
                continue;
            }
            let ptype = p.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let cat = if ptype == "tvshows" { "series" } else { "movies" };
            if let Some(item) = Self::to_catalog_item(&p, cat, "Resultados de búsqueda") {
                items.push(item);
            }
        }
        let total = items.len();
        self.remember_items(&items).await;
        self.set_cache(key, Value::Array(items.clone())).await;
        Ok(json!({ "items": items, "total": total, "cached": false }))
    }

    fn parse_id(id_str: &str) -> (String, String) {
        let s = id_str.strip_prefix("mz_").unwrap_or(id_str);
        if let Some((t, rest)) = s.split_once('_') {
            (t.to_string(), rest.to_string())
        } else {
            ("movies".to_string(), s.to_string())
        }
    }

    pub async fn detail(&self, dns: &DnsDoh, content_id: &str) -> Result<Value, String> {
        let (post_type, post_id) = Self::parse_id(content_id);
        let is_series = matches!(post_type.as_str(), "tvshows" | "animes" | "novels" | "ep");
        let cached = self.item_cache.read().await.get(content_id).cloned();

        if is_series {
            let ep_url = format!(
                "{}/single/episodes/list?_id={}&season=1&page=1&postsPerPage=100",
                BASE_API,
                url::form_urlencoded::byte_serialize(post_id.as_bytes()).collect::<String>()
            );
            let res = Self::fetch_json(dns, &ep_url).await.unwrap_or_else(|_| json!({}));
            let posts = res
                .pointer("/data/posts")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut seasons: Vec<u64> = res
                .pointer("/data/seasons")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
                        .collect()
                })
                .unwrap_or_default();
            if seasons.is_empty() {
                seasons.push(1);
            }
            let mut episodes = Vec::new();
            for (idx, ep) in posts.iter().enumerate() {
                let eid = ep.get("_id").map(|x| x.to_string().trim_matches('"').to_string()).unwrap_or_default();
                if eid.is_empty() {
                    continue;
                }
                let ep_num = ep
                    .get("episode_number")
                    .and_then(|v| v.as_u64())
                    .unwrap_or((idx + 1) as u64);
                let title = ep
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("Episodio {}", ep_num));
                let still = ep
                    .pointer("/images/still")
                    .and_then(|v| v.as_str())
                    .map(Self::resolve_image_url)
                    .unwrap_or_default();
                episodes.push(json!({
                    "id": format!("mz_ep_{}", eid),
                    "title": title,
                    "name": title,
                    "number": ep_num,
                    "duration": ep.get("runtime").and_then(|v| v.as_u64()).map(|m| format!("{} min", m)).unwrap_or_default(),
                    "quality": "HD",
                    "picture": still,
                    "seriesId": content_id
                }));
            }

            let mut item = cached.unwrap_or_else(|| {
                let fallback_title = posts
                    .first()
                    .and_then(|p| p.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Serie MovieZone");
                json!({
                    "id": content_id,
                    "title": fallback_title,
                    "name": fallback_title,
                    "kind": "serie",
                    "type": "teleplay",
                    "category": "series",
                    "source": "moviezone",
                    "portal": false
                })
            });
            if let Some(obj) = item.as_object_mut() {
                obj.insert("episodes".into(), json!(episodes));
                obj.insert("seasons".into(), json!(seasons));
            }
            Ok(json!({
                "item": item,
                "episodes": episodes,
                "seasons": seasons
            }))
        } else {
            let mut item = cached.unwrap_or_else(|| {
                json!({
                    "id": content_id,
                    "title": "Película MovieZone",
                    "name": "Película MovieZone",
                    "kind": "película",
                    "type": "movie",
                    "category": "movies",
                    "source": "moviezone",
                    "portal": false
                })
            });
            if let Some(obj) = item.as_object_mut() {
                obj.insert("episodes".into(), json!([]));
                obj.insert("seasons".into(), json!([]));
            }
            Ok(json!({
                "item": item,
                "episodes": [],
                "seasons": []
            }))
        }
    }

    fn unpack_dean_edwards(html: &str) -> Option<String> {
        let re = Regex::new(
            r#"return p\}\('((?:[^'\\]|\\.)*)',(\d+),(\d+),'([^']*)'\.split\('\|'\)"#,
        )
        .ok()?;
        let caps = re.captures(html)?;
        let p = caps
            .get(1)?
            .as_str()
            .replace("\\'", "'")
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
        let a: u32 = caps.get(2)?.as_str().parse().ok()?;
        let c: usize = caps.get(3)?.as_str().parse().ok()?;
        let dict: Vec<&str> = caps.get(4)?.as_str().split('|').collect();

        fn encode_base(mut n: usize, base: u32) -> String {
            let mut out = String::new();
            let b = base as usize;
            if n == 0 {
                return "0".to_string();
            }
            while n > 0 {
                let d = n % b;
                n /= b;
                let ch = if d < 10 {
                    (b'0' + d as u8) as char
                } else if d < 36 {
                    (b'a' + (d - 10) as u8) as char
                } else {
                    (b'A' + (d - 36) as u8) as char
                };
                out.push(ch);
            }
            out.chars().rev().collect()
        }

        let mut sym_map: HashMap<String, String> = HashMap::new();
        for i in (0..c).rev() {
            let key = encode_base(i, a);
            let val = dict
                .get(i)
                .copied()
                .filter(|s| !s.is_empty())
                .unwrap_or(&key)
                .to_string();
            sym_map.insert(key, val);
        }

        let word_re = Regex::new(r"\b\w+\b").ok()?;
        let unpacked = word_re.replace_all(&p, |w: &regex::Captures| {
            let token = &w[0];
            sym_map.get(token).cloned().unwrap_or_else(|| token.to_string())
        });
        Some(unpacked.to_string())
    }

    fn extract_subtitles(code: &str) -> Vec<Value> {
        let mut subs = Vec::new();
        let Ok(re) = Regex::new(r#"file:\s*["'](https?://[^"']+\.vtt[^"']*)["'][^}]*label:\s*["']([^"']+)["']"#) else {
            return subs;
        };
        for caps in re.captures_iter(code) {
            if subs.len() >= 10 {
                break;
            }
            let url = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let label = caps.get(2).map(|m| m.as_str()).unwrap_or("Español");
            let lower = label.to_ascii_lowercase();
            let lang = if lower.contains("span") || lower.contains("es") {
                "es"
            } else {
                "en"
            };
            if !url.is_empty() {
                subs.push(json!({
                    "lang": lang,
                    "url": url,
                    "format": "vtt"
                }));
            }
        }
        subs
    }

    fn extract_xvs_playback(html: &str) -> Option<(String, Option<String>)> {
        let guard_re = Regex::new(r"(?s)XVSPlaybackGuard\.create\(\s*(\{.*?\})\s*\)").ok()?;
        for caps in guard_re.captures_iter(html) {
            if let Some(raw_json) = caps.get(1).map(|m| m.as_str()) {
                if let Ok(val) = serde_json::from_str::<Value>(raw_json) {
                    let url = val.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if url.starts_with("http://") || url.starts_with("https://") {
                        let cred = val
                            .get("credential")
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                        return Some((url.to_string(), cred));
                    }
                }
            }
        }
        None
    }

    fn extract_playback_form(html: &str, base_url: &str) -> Option<(String, String)> {
        let form_re = Regex::new(r#"(?is)<form\b([^>]*)>(.*?)</form>"#).ok()?;
        let action_re = Regex::new(r#"(?is)\baction\s*=\s*["']([^"']*)["']"#).ok()?;
        let input_re = Regex::new(r#"(?is)<input\b([^>]+)>"#).ok()?;
        let name_re = Regex::new(r#"(?is)\bname\s*=\s*(?:"([^"]*)"|'([^']*)')"#).ok()?;
        let val_re = Regex::new(r#"(?is)\bvalue\s*=\s*(?:"([^"]*)"|'([^']*)')"#).ok()?;

        for form_caps in form_re.captures_iter(html) {
            let attrs = form_caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let body = form_caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let is_playback = attrs.to_ascii_lowercase().contains("playback")
                || body.contains("pg_challenge")
                || body.contains("pg_credential");
            if !is_playback {
                continue;
            }

            let raw_action = action_re
                .captures(attrs)
                .and_then(|c| c.get(1))
                .map(|m| Self::decode_entities(m.as_str()))
                .unwrap_or_default();
            let post_url = if raw_action.is_empty() {
                base_url.to_string()
            } else {
                url::Url::parse(base_url)
                    .and_then(|u| u.join(&raw_action))
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| base_url.to_string())
            };

            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            let mut count = 0usize;
            for inp in input_re.captures_iter(body) {
                let iattrs = inp.get(1).map(|m| m.as_str()).unwrap_or("");
                let name = name_re
                    .captures(iattrs)
                    .and_then(|c| c.get(1).or_else(|| c.get(2)))
                    .map(|m| Self::decode_entities(m.as_str()))
                    .unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                let value = val_re
                    .captures(iattrs)
                    .and_then(|c| c.get(1).or_else(|| c.get(2)))
                    .map(|m| Self::decode_entities(m.as_str()))
                    .unwrap_or_default();
                ser.append_pair(&name, &value);
                count += 1;
            }
            if count > 0 {
                return Some((post_url, ser.finish()));
            }
        }
        None
    }

    async fn resolve_vimeos(&self, dns: &DnsDoh, v_url: &str) -> Option<Value> {
        let (html, cookie) = Self::fetch_text_with_cookies(dns, v_url, Some("https://lamovie.org/"))
            .await
            .ok()?;
        let v_origin = Self::origin_of(v_url);

        let build_result = |stream_url: String, cred: Option<String>, sub_source: &str| {
            let mut hdrs = serde_json::Map::new();
            hdrs.insert("Referer".into(), json!(format!("{}/", v_origin)));
            hdrs.insert("Origin".into(), json!(v_origin));
            hdrs.insert("User-Agent".into(), json!(USER_AGENT));
            if let Some(c) = cred {
                hdrs.insert("X-XVS-Playback".into(), json!(c));
            }
            let subs = Self::extract_subtitles(sub_source);
            json!({
                "url": stream_url,
                "mime": "application/vnd.apple.mpegurl",
                "headers": Value::Object(hdrs),
                "subtitles": subs,
                "duration": 0,
                "isHls": true,
                "source": "moviezone"
            })
        };

        if let Some((stream_url, cred)) = Self::extract_xvs_playback(&html) {
            return Some(build_result(stream_url, cred, &html));
        }

        if let Some((post_url, form_body)) = Self::extract_playback_form(&html, v_url) {
            if let Ok(post_html) = Self::post_form(dns, &post_url, form_body, v_url, &v_origin, &cookie).await {
                if let Some((stream_url, cred)) = Self::extract_xvs_playback(&post_html) {
                    return Some(build_result(stream_url, cred, &post_html));
                }
                if let Some(unpacked) = Self::unpack_dean_edwards(&post_html) {
                    let m3u8_re = Regex::new(r#"file:\s*["'](https?://[^"']+\.m3u8[^"']*)["']"#).ok()?;
                    if let Some(cap) = m3u8_re.captures(&unpacked) {
                        return Some(build_result(cap[1].to_string(), None, &unpacked));
                    }
                }
            }
        }

        if let Some(unpacked) = Self::unpack_dean_edwards(&html) {
            let m3u8_re = Regex::new(r#"file:\s*["'](https?://[^"']+\.m3u8[^"']*)["']"#).ok()?;
            if let Some(cap) = m3u8_re.captures(&unpacked) {
                return Some(build_result(cap[1].to_string(), None, &unpacked));
            }
        }

        None
    }

    pub async fn resolve(
        &self,
        dns: &DnsDoh,
        content_id: &str,
        series_content_id: Option<&str>,
    ) -> Result<Value, String> {
        let id_to_resolve = match series_content_id {
            Some(s) if !s.is_empty() && (content_id.is_empty() || content_id == s) => s,
            _ => content_id,
        };
        let (post_type, post_id) = Self::parse_id(id_to_resolve);
        let is_series = matches!(post_type.as_str(), "tvshows" | "animes" | "novels");
        let actual_post_id = if is_series {
            let ep_u = format!(
                "{}/single/episodes/list?_id={}&season=1&page=1&postsPerPage=1",
                BASE_API,
                url::form_urlencoded::byte_serialize(post_id.as_bytes()).collect::<String>()
            );
            Self::fetch_json(dns, &ep_u)
                .await
                .ok()
                .and_then(|v| {
                    v.pointer("/data/posts/0/_id")
                        .map(|x| x.to_string().trim_matches('"').to_string())
                })
                .filter(|s| !s.is_empty())
                .unwrap_or(post_id)
        } else {
            post_id
        };

        let player_url = format!(
            "{}/player?postId={}&demo=0",
            BASE_API,
            url::form_urlencoded::byte_serialize(actual_post_id.as_bytes()).collect::<String>()
        );
        let res = Self::fetch_json(dns, &player_url).await?;
        let embeds = res
            .pointer("/data/embeds")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if embeds.is_empty() {
            return Err("MovieZone: no hay servidores de video disponibles".to_string());
        }

        let mut valid: Vec<String> = embeds
            .iter()
            .filter_map(|e| e.get("url").and_then(|v| v.as_str()))
            .filter(|u| !u.contains("embed.html?v=1"))
            .map(|u| Self::decode_entities(u))
            .collect();

        valid.sort_by_key(|u| {
            if u.contains("vimeos.net") || u.contains("videoapp.zip") {
                0
            } else {
                1
            }
        });

        let iframe_re = Regex::new(r#"(?i)<iframe[^>]+src=["'](https?://[^"']+)["']"#).unwrap();

        for embed_url in valid {
            let target = if embed_url.contains("videoapp.zip") {
                if let Ok(html) = Self::fetch_text(dns, &embed_url, Some("https://lamovie.org/")).await {
                    if let Some(cap) = iframe_re.captures(&html) {
                        Self::decode_entities(&cap[1])
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            } else if embed_url.contains("vimeos.net") {
                embed_url
            } else {
                continue;
            };

            if let Some(resolved) = self.resolve_vimeos(dns, &target).await {
                return Ok(resolved);
            }
        }

        Err("MovieZone: no se pudo extraer stream compatible".to_string())
    }
}
