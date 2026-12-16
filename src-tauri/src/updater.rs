use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

use crate::dns_doh::now_ms;

pub const GITHUB_OWNER: &str = "dgsayago22102-lgtm";
pub const GITHUB_REPO: &str = "hydra-port-rust";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
    pub error: String,
    pub target_version: String,
}

impl Default for UpdateProgress {
    fn default() -> Self {
        Self {
            phase: "idle".to_string(),
            percent: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            message: String::new(),
            error: String::new(),
            target_version: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub return_value: bool,
    pub update_available: bool,
    pub current_version: String,
    pub latest_version: String,
    pub download_url: String,
    pub asset_name: String,
    pub asset_size: u64,
    pub sha256: String,
    pub changelog: String,
    pub release_date: String,
    pub html_url: String,
    pub no_releases_yet: bool,
}

#[derive(Clone)]
pub struct AppUpdater {
    progress: Arc<RwLock<UpdateProgress>>,
    cached_check: Arc<RwLock<Option<(u64, UpdateCheckResult)>>>,
}

impl Default for AppUpdater {
    fn default() -> Self {
        Self::new()
    }
}

impl AppUpdater {
    pub fn new() -> Self {
        Self {
            progress: Arc::new(RwLock::new(UpdateProgress::default())),
            cached_check: Arc::new(RwLock::new(None)),
        }
    }

    pub async fn status(&self) -> UpdateProgress {
        self.progress.read().await.clone()
    }

    fn parse_semver(raw: &str) -> (u64, u64, u64) {
        let cleaned = raw.trim().trim_start_matches(['v', 'V']);
        let main_part = cleaned.split(['-', '+']).next().unwrap_or("");
        let mut nums = main_part.split('.').map(|p| {
            let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        });
        (
            nums.next().unwrap_or(0),
            nums.next().unwrap_or(0),
            nums.next().unwrap_or(0),
        )
    }

    fn is_newer(latest: &str, current: &str) -> bool {
        Self::parse_semver(latest) > Self::parse_semver(current)
    }

    pub fn is_allowed_github_url(raw_url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(raw_url) else {
            return false;
        };
        if !parsed.scheme().eq_ignore_ascii_case("https") {
            return false;
        }
        let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
            return false;
        };
        host == "github.com"
            || host == "api.github.com"
            || host == "raw.githubusercontent.com"
            || host.ends_with(".githubusercontent.com")
    }

    fn github_redirect_policy() -> reqwest::redirect::Policy {
        reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 {
                attempt.error(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "Demasiadas redirecciones desde GitHub Releases",
                ))
            } else if Self::is_allowed_github_url(attempt.url().as_str()) {
                attempt.follow()
            } else {
                attempt.error(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Redirección rechazada fuera de dominios oficiales de GitHub",
                ))
            }
        })
    }

    fn build_github_client() -> Result<reqwest::Client, String> {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(4)
            .tcp_keepalive(Duration::from_secs(20))
            .redirect(Self::github_redirect_policy())
            .build()
            .map_err(|e| format!("Error creando cliente de actualización: {}", e))
    }

    fn extract_sha256_from_text(text: &str, asset_name: &str) -> String {
        let lower_asset = asset_name.to_ascii_lowercase();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !lower_asset.is_empty() && trimmed.to_ascii_lowercase().contains(&lower_asset) {
                for tok in trimmed.split(|c: char| c.is_whitespace() || c == ':' || c == '=') {
                    if tok.len() == 64 && tok.chars().all(|c| c.is_ascii_hexdigit()) {
                        return tok.to_ascii_lowercase();
                    }
                }
            }
        }
        for tok in text.split(|c: char| !c.is_ascii_hexdigit()) {
            if tok.len() == 64 {
                return tok.to_ascii_lowercase();
            }
        }
        String::new()
    }

    fn select_windows_asset(assets: &[Value]) -> Option<(String, String, u64, String)> {
        let mut best: Option<(i32, String, String, u64, String)> = None;
        for asset in assets {
            let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let dl = asset
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if name.is_empty() || dl.is_empty() || !Self::is_allowed_github_url(dl) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let score = if lower.ends_with("-setup.exe") || (lower.ends_with(".exe") && lower.contains("setup")) {
                if lower.contains("x64") || lower.contains("win") || lower.contains("hydra") {
                    100
                } else {
                    90
                }
            } else if lower.ends_with(".exe") && !lower.contains("portable") {
                80
            } else if lower.ends_with(".msi") {
                70
            } else if lower.ends_with(".exe") {
                60
            } else {
                0
            };
            if score == 0 {
                continue;
            }
            let size = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let digest_raw = asset.get("digest").and_then(|v| v.as_str()).unwrap_or("");
            let sha = digest_raw
                .strip_prefix("sha256:")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
                .unwrap_or_default();

            if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
                best = Some((score, name.to_string(), dl.to_string(), size, sha));
            }
        }
        best.map(|(_, n, u, s, h)| (n, u, s, h))
    }

    pub async fn check_for_updates(&self, force: bool) -> Result<UpdateCheckResult, String> {
        let current = env!("CARGO_PKG_VERSION").to_string();
        if !force {
            if let Some((at, res)) = self.cached_check.read().await.as_ref() {
                if now_ms().saturating_sub(*at) < 300_000 {
                    return Ok(res.clone());
                }
            }
        }

        let client = Self::build_github_client()?;
        let api_url = format!(
            "https://api.github.com/repos/{}/{}/releases/latest",
            GITHUB_OWNER, GITHUB_REPO
        );
        let resp = client
            .get(&api_url)
            .header("User-Agent", format!("HydraPortWindows/{}", current))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| format!("No se pudo consultar GitHub Releases: {}", e))?;

        let status = resp.status();
        if status.as_u16() == 404 {
            let empty = UpdateCheckResult {
                return_value: true,
                update_available: false,
                current_version: current.clone(),
                latest_version: current,
                download_url: String::new(),
                asset_name: String::new(),
                asset_size: 0,
                sha256: String::new(),
                changelog: String::new(),
                release_date: String::new(),
                html_url: format!("https://github.com/{}/{}/releases", GITHUB_OWNER, GITHUB_REPO),
                no_releases_yet: true,
            };
            *self.cached_check.write().await = Some((now_ms(), empty.clone()));
            return Ok(empty);
        }

        if !status.is_success() {
            return Err(format!("GitHub respondió HTTP {}", status.as_u16()));
        }

        let rel: Value = resp
            .json()
            .await
            .map_err(|e| format!("Respuesta inválida de GitHub: {}", e))?;

        let tag = rel
            .get("tag_name")
            .and_then(|v| v.as_str())
            .unwrap_or(&current);
        let latest = tag.trim().trim_start_matches(['v', 'V']).to_string();
        let body = rel
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let published_at = rel
            .get("published_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(10)
            .collect::<String>();
        let html_url = rel
            .get("html_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let assets = rel
            .get("assets")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let (asset_name, download_url, asset_size, mut sha256) =
            Self::select_windows_asset(&assets).unwrap_or_default();

        if sha256.is_empty() && !asset_name.is_empty() {
            sha256 = Self::extract_sha256_from_text(&body, &asset_name);
        }
        if sha256.is_empty() && !asset_name.is_empty() {
            for asset in &assets {
                let aname = asset
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let adl = asset
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if (aname.ends_with(".sha256") || aname.contains("checksum") || aname.contains("sha256sums"))
                    && Self::is_allowed_github_url(adl)
                {
                    if let Ok(r) = client
                        .get(adl)
                        .header("User-Agent", format!("HydraPortWindows/{}", current))
                        .send()
                        .await
                    {
                        if let Ok(txt) = r.text().await {
                            sha256 = Self::extract_sha256_from_text(&txt, &asset_name);
                            if !sha256.is_empty() {
                                break;
                            }
                        }
                    }
                }
            }
        }

        let update_available =
            !latest.is_empty() && Self::is_newer(&latest, &current) && !download_url.is_empty();

        let res = UpdateCheckResult {
            return_value: true,
            update_available,
            current_version: current,
            latest_version: if latest.is_empty() {
                env!("CARGO_PKG_VERSION").to_string()
            } else {
                latest
            },
            download_url,
            asset_name,
            asset_size,
            sha256,
            changelog: body,
            release_date: published_at,
            html_url,
            no_releases_yet: false,
        };
        *self.cached_check.write().await = Some((now_ms(), res.clone()));
        Ok(res)
    }

    pub async fn download_and_prepare(&self) -> Result<(PathBuf, PathBuf, UpdateCheckResult), String> {
        {
            let mut p = self.progress.write().await;
            if p.phase == "downloading" || p.phase == "verifying" || p.phase == "installing" {
                return Err("Ya hay una actualización en curso".to_string());
            }
            *p = UpdateProgress {
                phase: "downloading".to_string(),
                percent: 0,
                downloaded_bytes: 0,
                total_bytes: 0,
                message: "Buscando paquete en GitHub Releases…".to_string(),
                error: String::new(),
                target_version: String::new(),
            };
        }

        let check = match self.check_for_updates(true).await {
            Ok(c) => c,
            Err(e) => {
                let mut p = self.progress.write().await;
                p.phase = "error".to_string();
                p.error = e.clone();
                return Err(e);
            }
        };

        if !check.update_available || check.download_url.is_empty() {
            let msg = if check.no_releases_yet {
                "No hay lanzamientos publicados en GitHub Releases".to_string()
            } else {
                format!("Ya tienes la versión más reciente (v{})", check.current_version)
            };
            let mut p = self.progress.write().await;
            p.phase = "idle".to_string();
            p.message = msg.clone();
            return Err(msg);
        }

        if !Self::is_allowed_github_url(&check.download_url) {
            let msg = "URL de descarga rechazada por política de seguridad".to_string();
            let mut p = self.progress.write().await;
            p.phase = "error".to_string();
            p.error = msg.clone();
            return Err(msg);
        }

        let temp_dir = std::env::temp_dir().join(format!("hydra-port-update-{}", now_ms()));
        tokio::fs::create_dir_all(&temp_dir)
            .await
            .map_err(|e| format!("No se pudo crear carpeta temporal: {}", e))?;

        let safe_name: String = check
            .asset_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        let file_name = if safe_name.is_empty() {
            "HydraPortWindows-setup.exe".to_string()
        } else {
            safe_name
        };
        let dest_path = temp_dir.join(&file_name);

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .connect_timeout(Duration::from_secs(15))
            .redirect(Self::github_redirect_policy())
            .build()
            .map_err(|e| format!("Error creando cliente de descarga: {}", e))?;

        let resp = match client
            .get(&check.download_url)
            .header("User-Agent", format!("HydraPortWindows/{}", check.current_version))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                let msg = format!("Descarga fallida (HTTP {})", r.status().as_u16());
                let mut p = self.progress.write().await;
                p.phase = "error".to_string();
                p.error = msg.clone();
                return Err(msg);
            }
            Err(e) => {
                let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                let msg = format!("Error descargando instalador: {}", e);
                let mut p = self.progress.write().await;
                p.phase = "error".to_string();
                p.error = msg.clone();
                return Err(msg);
            }
        };

        let total_bytes = resp.content_length().unwrap_or(check.asset_size);
        {
            let mut p = self.progress.write().await;
            p.total_bytes = total_bytes;
            p.target_version = check.latest_version.clone();
            p.message = format!("Descargando v{}…", check.latest_version);
        }

        let mut file = tokio::fs::File::create(&dest_path)
            .await
            .map_err(|e| format!("No se pudo crear archivo temporal: {}", e))?;

        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut header_probe: Vec<u8> = Vec::with_capacity(8);
        let mut stream = resp.bytes_stream();

        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(e) => {
                    drop(file);
                    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                    let msg = format!("Error durante la descarga: {}", e);
                    let mut p = self.progress.write().await;
                    p.phase = "error".to_string();
                    p.error = msg.clone();
                    return Err(msg);
                }
            };
            if header_probe.len() < 8 {
                let take = (8 - header_probe.len()).min(chunk.len());
                header_probe.extend_from_slice(&chunk[..take]);
            }
            hasher.update(&chunk);
            if let Err(e) = file.write_all(&chunk).await {
                drop(file);
                let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                let msg = format!("Error escribiendo instalador: {}", e);
                let mut p = self.progress.write().await;
                p.phase = "error".to_string();
                p.error = msg.clone();
                return Err(msg);
            }
            downloaded += chunk.len() as u64;
            let pct = if total_bytes > 0 {
                ((downloaded.saturating_mul(100)) / total_bytes).min(100) as u8
            } else {
                0
            };
            let mut p = self.progress.write().await;
            p.downloaded_bytes = downloaded;
            p.percent = pct;
        }
        let _ = file.flush().await;
        drop(file);

        {
            let mut p = self.progress.write().await;
            p.phase = "verifying".to_string();
            p.percent = 100;
            p.message = "Verificando integridad del paquete…".to_string();
        }

        let is_exe = dest_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        let is_msi = dest_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("msi"))
            .unwrap_or(false);

        let valid_magic = (is_exe && header_probe.starts_with(b"MZ"))
            || (is_msi && header_probe.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]));
        if downloaded < 500_000 || !valid_magic {
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            let msg = "El archivo descargado no es un instalador válido de Windows".to_string();
            let mut p = self.progress.write().await;
            p.phase = "error".to_string();
            p.error = msg.clone();
            return Err(msg);
        }

        let actual_sha256 = hex::encode(hasher.finalize());
        if !check.sha256.is_empty() && actual_sha256 != check.sha256 {
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            let msg = "La verificación de integridad SHA-256 no coincide; descarga descartada".to_string();
            let mut p = self.progress.write().await;
            p.phase = "error".to_string();
            p.error = msg.clone();
            return Err(msg);
        }

        {
            let mut p = self.progress.write().await;
            p.phase = "installing".to_string();
            p.message = format!("Instalando v{} y reiniciando…", check.latest_version);
        }

        Ok((dest_path, temp_dir, check))
    }

    pub fn spawn_windows_installer(
        installer_path: &Path,
        temp_dir: &Path,
        current_exe: Option<PathBuf>,
    ) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;

            let pid = std::process::id();
            let inst_str = installer_path
                .to_string_lossy()
                .replace('\'', "''");
            let temp_str = temp_dir.to_string_lossy().replace('\'', "''");
            let exe_fallback = current_exe
                .as_ref()
                .map(|p| p.to_string_lossy().replace('\'', "''"))
                .unwrap_or_default();
            let is_msi = installer_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("msi"))
                .unwrap_or(false);

            let install_cmd = if is_msi {
                format!(
                    "Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', '{}', '/passive', '/norestart') -Wait",
                    inst_str
                )
            } else {
                format!(
                    "Start-Process -FilePath '{}' -ArgumentList @('/S') -Wait",
                    inst_str
                )
            };

            let script = format!(
                concat!(
                    "try {{ Wait-Process -Id {pid} -Timeout 15 -ErrorAction SilentlyContinue }} catch {{}}; ",
                    "Start-Sleep -Milliseconds 500; ",
                    "{install_cmd}; ",
                    "Remove-Item -LiteralPath '{temp_str}' -Recurse -Force -ErrorAction SilentlyContinue; ",
                    "$candidates = @(",
                    "  (Join-Path $env:LOCALAPPDATA 'Hydra Port Windows\\hydra-launcher.exe'),",
                    "  (Join-Path $env:ProgramFiles 'Hydra Port Windows\\hydra-launcher.exe'),",
                    "  '{exe_fallback}'",
                    "); ",
                    "foreach ($c in $candidates) {{ if ($c -and (Test-Path -LiteralPath $c)) {{ Start-Process -FilePath $c; break }} }}"
                ),
                pid = pid,
                install_cmd = install_cmd,
                temp_str = temp_str,
                exe_fallback = exe_fallback
            );

            std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    &script,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("No se pudo lanzar el instalador: {}", e))?;
            Ok(())
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (installer_path, temp_dir, current_exe);
            Err("La instalación automática solo está disponible en Windows".to_string())
        }
    }

    pub fn to_check_json(res: &UpdateCheckResult) -> Value {
        json!({
            "returnValue": true,
            "updateAvailable": res.update_available,
            "currentVersion": res.current_version,
            "latestVersion": res.latest_version,
            "downloadUrl": res.download_url,
            "assetName": res.asset_name,
            "assetSize": res.asset_size,
            "sha256": res.sha256,
            "changelog": res.changelog,
            "releaseDate": res.release_date,
            "htmlUrl": res.html_url,
            "noReleasesYet": res.no_releases_yet,
            "repoUrl": format!("https://github.com/{}/{}", GITHUB_OWNER, GITHUB_REPO)
        })
    }
}
