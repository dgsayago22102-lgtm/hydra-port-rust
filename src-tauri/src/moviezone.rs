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

    async fn fetch_text(dns: &DnsDoh, target_url: &str, referer: Option<&str>) -> Result<String, String> {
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

        let client = dns.build_pinned_client(&host, &ip, port, 12_000, true).await?;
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
        resp.text().await.map_err(|e| e.to_string())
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
            let title = posts
                .first()
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("Serie MovieZone");
            Ok(json!({
                "item": {
                    "id": content_id,
                    "title": title,
                    "name": title,
                    "kind": "serie",
                    "type": "teleplay",
                    "category": "series",
                    "episodes": episodes,
                    "seasons": seasons,
                    "source": "moviezone",
                    "portal": false
                },
                "episodes": episodes,
                "seasons": seasons
            }))
        } else {
            Ok(json!({
                "item": {
                    "id": content_id,
                    "title": "Película MovieZone",
                    "name": "Película MovieZone",
                    "kind": "película",
                    "type": "movie",
                    "category": "movies",
                    "episodes": [],
                    "seasons": [],
                    "source": "moviezone",
                    "portal": false
                },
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
            .map(|u| u.to_string())
            .collect();

        valid.sort_by_key(|u| {
            if u.contains("vimeos.net") || u.contains("videoapp.zip") {
                0
            } else {
                1
            }
        });

        let m3u8_re = Regex::new(r#"file:\s*["'](https?://[^"']+\.m3u8[^"']*)["']"#).unwrap();
        let iframe_re = Regex::new(r#"<iframe[^>]+src=["'](https?://[^"']+)["']"#).unwrap();

        for embed_url in valid {
            let target = if embed_url.contains("videoapp.zip") {
                if let Ok(html) = Self::fetch_text(dns, &embed_url, Some("https://lamovie.org/")).await {
                    if let Some(cap) = iframe_re.captures(&html) {
                        cap[1].to_string()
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

            if let Ok(html) = Self::fetch_text(dns, &target, Some("https://lamovie.org/")).await {
                if let Some(unpacked) = Self::unpack_dean_edwards(&html) {
                    if let Some(cap) = m3u8_re.captures(&unpacked) {
                        return Ok(json!({
                            "url": &cap[1],
                            "mime": "application/vnd.apple.mpegurl",
                            "headers": {
                                "Referer": "https://vimeos.net/",
                                "User-Agent": USER_AGENT
                            },
                            "subtitles": [],
                            "duration": 0,
                            "isHls": true,
                            "source": "moviezone"
                        }));
                    }
                }
            }
        }

        Err("MovieZone: no se pudo extraer stream compatible".to_string())
    }
}
