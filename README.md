<div align="center">

<img src="webos/fidelity/images/hydra-port-windows.png" alt="Hydra Port Windows" width="210" />

# Hydra Port Windows

**Aplicación nativa de escritorio para Windows (Rust + Tauri v2)** — TV en vivo, películas, series y anime con catálogo en tiempo real, reproducción directa, evasión DNS-over-HTTPS y relay FFmpeg integrado para **Modo Fluido**.

![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011%20(x64)-0078D4?style=flat-square&logo=windows&logoColor=white)
![Rust + Tauri](https://img.shields.io/badge/Rust%20%2B%20Tauri-v2-0ea5e9?style=flat-square&logo=tauri&logoColor=white)
![Diseño](https://img.shields.io/badge/UI-1920%C3%971080%20Fluent%20Sapphire-0284c7?style=flat-square)
![Versión](https://img.shields.io/badge/versi%C3%B3n-3.1.96-ffb900?style=flat-square)
![Licencia](https://img.shields.io/badge/c%C3%B3digo-MIT-2ea44f?style=flat-square)

[Instalación para usuarios](#instalación-para-usuarios) ·
[Compilar y ejecutar (VS Code)](#compilar-y-ejecutar-en-windows) ·
[Funcionalidades](#funcionalidades) ·
[Arquitectura](#arquitectura) ·
[Problemas frecuentes](#problemas-frecuentes) ·
[Licencia](#aviso-legal-y-licencia)

</div>

> [!NOTE]
> **Créditos al proyecto original:** este proyecto parte del port comunitario original de **LG webOS** creado por [**cristianco7**](https://github.com/cristianco7/XUPER-HYDRA-PORT-WEBOS), rediseñado visualmente para escritorio y migrado a **Rust + Tauri v2** para ejecutarse de forma nativa en Windows sin depender de Node.js ni navegador externo.

---

## Instalación para usuarios

Pensado para que cualquier persona haga **doble clic** y funcione al instante:

1. Descarga el instalador `.exe` (o `.msi`) desde la sección **Releases** del repositorio.
2. Ejecútalo con doble clic y sigue el asistente de instalación.
3. Abre **Hydra Port Windows** desde el menú Inicio o el acceso directo del escritorio.

> **Sin requisitos adicionales:** el instalador empaqueta el motor nativo en Rust, la interfaz web, **FFmpeg** (como sidecar para *Modo Fluido*) y el bootstrapper de **Microsoft WebView2** en caso de que el equipo no lo tenga instalado.

---

## Qué incluye esta versión nativa

| Área | Estado |
|---|---|
| Interfaz nativa **Hydra Port Windows** | ✅ Tema *Midnight Sapphire* + azul eléctrico Windows + barra de carga animada |
| Inicio, detalle, búsqueda, historial, favoritos y ajustes | ✅ Funcionando con catálogo en tiempo real y caché instantáneo |
| TV en vivo | ✅ Categorías, búsqueda, favoritos persistentes y canales curados (TV Plus) |
| Addons y listas IPTV (`.m3u` / `.m3u8`) | ✅ Administrador integrado con listas preconfiguradas y URLs personalizadas |
| Catálogo VOD (películas, series, anime y novelas) | ✅ Carruseles horizontales, paginación y explorador «Ver más» |
| Reproductor HLS / TS / MP4 | ✅ Controles por teclado, ratón y mando (D-pad), ±10 s, audio y subtítulos |
| «Modo Fluido» (relay FFmpeg local en Rust) | ✅ Convierte streams TS/HEVC a fMP4 (`hvc1`) en `127.0.0.1` |
| Evasión de bloqueos DNS (DoH) y DPI (CacheFly SNI) | ✅ Multi-resolvedor DoH en paralelo + diagnóstico de red integrado |
| Empaquetado nativo `.exe` (NSIS) y `.msi` | ✅ Mediante Tauri v2 (`src-tauri/tauri.conf.json`) |

---

## Funcionalidades

- **Interfaz Windows renovada (`hydra-windows-theme.css`)**: diseñada sobre un lienzo oscuro zafiro con acentos azul eléctrico (`#0078D4` / `#0EA5E9`) y detalles ámbar (`#FFB900`), tipografía *Outfit* / *Plus Jakarta Sans* / *JetBrains Mono* y pantalla de bienvenida con barra de progreso animada.
- **Inicio con 7 secciones**: TV en vivo, Destacados, Película, Series, Kids, Anime y Explorar, además de acceso directo a tu biblioteca y ajustes.
- **TV en vivo**: parrilla lateral, filtrado por categorías del portal, buscador rápido, favoritos con persistencia local y acceso rápido a últimos canales vistos.
- **Detalle VOD**: sinopsis expandible, puntuación, reparto, géneros, selector de temporadas y episodios, recomendaciones y selector de idioma/subtítulos.
- **Reproductor**: barra OSD con auto-ocultado, barra de progreso con seek, cambio de relación de aspecto, selector de pista de audio y subtítulos configurables (tamaño, color y fondo).
- **«Modo Fluido» por título**: arranca el relay local de FFmpeg bajo demanda para títulos con tirones o pistas MPEG-TS/HEVC, con respaldo automático a modo Normal si falla el arranque.
- **Rescate de sesión y red**: pool de semillas con expiración automática, resolución previa **DNS-over-HTTPS** (Cloudflare, Google, AdGuard, AliDNS, DNS.SB, NextDNS) y respaldo SNI para redes con filtrado DPI.

---

## Compilar y ejecutar en Windows

Si descargaste el código fuente y quieres abrirlo o compilarlo desde **VS Code**:

### 1. Requisitos (solo la primera vez)

- **Rust** (`rustup` + `cargo`) — [rustup.rs](https://rustup.rs/)
- **Visual Studio C++ Build Tools** (carga de trabajo *Desarrollo para el escritorio con C++*)
- **Tauri CLI v2**:
  ```powershell
  cargo install tauri-cli --version "^2"
  ```

### 2. Preparar el sidecar de FFmpeg (solo la primera vez)

Abre la terminal de PowerShell en VS Code (`Ctrl + Ñ`) en la raíz del proyecto y ejecuta:

```powershell
powershell -ExecutionPolicy Bypass -File .\tools\setup-tauri-ffmpeg.ps1
```

Esto descarga `ffmpeg.exe` desde GitHub (con barra de progreso) y lo deja en `src-tauri\binaries\ffmpeg-x86_64-pc-windows-msvc.exe` listo para empaquetarse con la app.

### 3. Ejecutar en modo desarrollo

```powershell
cargo tauri dev
```

*(La primera compilación de Rust descargará y compilará las dependencias; las siguientes ejecuciones tardan pocos segundos).*

### 4. Compilar el instalador final (`.exe` y `.msi`)

```powershell
cargo tauri build
```

Los instaladores finales quedan listos para distribuir en:

- `src-tauri\target\release\hydra-launcher.exe`
- `src-tauri\target\release\bundle\nsis\Hydra Port Windows_3.1.96_x64-setup.exe`
- `src-tauri\target\release\bundle\msi\Hydra Port Windows_3.1.96_x64_en-US.msi`

### Vista previa rápida en navegador (sin Rust)

Si solo quieres probar cambios de interfaz en el navegador usando Node.js:

```powershell
npm start
```

Luego abre `http://localhost:3000`. Para ejecutar las pruebas de regresión de la interfaz:

```powershell
node --test tests/ui-regression.test.js
```

---

## Arquitectura

La aplicación web (`webos/fidelity/`) se carga dentro de una ventana nativa **WebView2** gestionada por **Tauri v2**, conectada por loopback HTTP a un servidor **Axum** embebido en Rust que sustituye al antiguo servicio Node:

```
┌─────────────────────────── Ventana Nativa Windows (Tauri v2 / WebView2) ───────────────────────────┐
│                                                                                                     │
│  Frontend (webos/fidelity/)                                                                         │
│  ├─ index.html + css/style.css + ui-refresh.css + clean.css + hydra-windows-theme.css               │
│  ├─ js/app.js                  navegación, catálogo, reproductor HLS.js, favoritos, ajustes         │
│  ├─ data/portal.js             snapshot inicial para primer pintado inmediato                       │
│  └─ images/hydra-port-windows.png                                                                   │
│                                      │ HTTP loopback (?service=http://127.0.0.1:<puerto>)           │
│                                      ▼                                                              │
│  Backend Nativo en Rust (src-tauri/src/)                                                            │
│  ├─ lib.rs                     ventana WebView2, comandos Tauri y servidor Axum en segundo plano    │
│  ├─ portal_api.rs              autenticación, catálogo, búsqueda, detalle y resolución de streams   │
│  ├─ portal_crypto.rs           cifrado/descifrado 3DES-EDE/ECB/PKCS7 del protocolo del portal       │
│  ├─ seeds.rs                   gestión de pool de semillas con expiración y rescate regional        │
│  ├─ dns_doh.rs                 resolvedor DNS-over-HTTPS multi-proveedor en paralelo                │
│  ├─ tvplus.rs / moviezone.rs   fuentes curadas de canales en vivo y contenido VOD                   │
│  ├─ media_proxy.rs             proxy HTTP/HTTPS, normalización HLS en vivo y respaldo SNI CacheFly  │
│  └─ ffmpeg_relay.rs            relay TS/HEVC -> fMP4 (hvc1) sobre 127.0.0.1 para Modo Fluido        │
│                                      │                                                              │
│                                      └─► Sidecar: ffmpeg-x86_64-pc-windows-msvc.exe                 │
└─────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

---

## Estructura del repositorio

```text
hydra-port-windows/
├─ src-tauri/                       Backend nativo en Rust y empaquetado Tauri v2
│  ├─ src/                          Módulos Rust (Axum, DoH, 3DES, proxy HLS, relay FFmpeg)
│  ├─ binaries/                     Binario sidecar ffmpeg para Windows
│  ├─ capabilities/                 Permisos de ventana Tauri v2
│  ├─ icons/                        Íconos nativos de Windows (icon.ico / icon.png)
│  ├─ Cargo.toml                    Dependencias y metadatos del crate Rust
│  └─ tauri.conf.json               Configuración de bundle NSIS/MSI, ventana y sidecar
├─ webos/fidelity/                  Interfaz principal 1920×1080 escalable
│  ├─ index.html                    Entrada principal y pantallas
│  ├─ css/                          Estilos base + hydra-windows-theme.css
│  ├─ js/                           app.js, hls.min.js, puente webOS/Tauri
│  ├─ data/ & config/               Snapshot inicial y configuración local
│  └─ images/ & assets/             Emblema Hydra Port Windows y recursos gráficos
├─ tools/
│  ├─ setup-tauri-ffmpeg.ps1        Descarga automática del sidecar FFmpeg para Tauri
│  ├─ chrome-server.mjs             Servidor local de desarrollo para vista web
│  └─ ...                           Utilidades auxiliares y scripts heredados
├─ tests/                           Pruebas automáticas de regresión de interfaz
├─ server.mjs & package.json        Punto de entrada para vista previa web en Node.js
├─ AGENTS.md                        Contratos protegidos de reproducción, TV en vivo y DoH
├─ LICENSE                          Licencia MIT del código propio
└─ THIRD_PARTY.md                   Atribuciones de terceros
```

---

## Problemas frecuentes

| Síntoma | Causa y solución |
|---|---|
| `setup-tauri-ffmpeg.ps1` se queda colgado descargando | Cierra con `Ctrl + C` y vuelve a ejecutar `.\tools\setup-tauri-ffmpeg.ps1` (ya prioriza GitHub con `curl.exe` y barra de progreso) o coloca manualmente `ffmpeg.exe` en `src-tauri\binaries\ffmpeg-x86_64-pc-windows-msvc.exe`. |
| Error al compilar con `tauri-build` en Windows | Verifica tener instaladas las **Visual Studio C++ Build Tools** (*Desktop development with C++*) y haber reiniciado VS Code después de instalar Rust. |
| El **Modo Fluido** indica que falta FFmpeg | Ejecuta `.\tools\setup-tauri-ffmpeg.ps1` antes de `cargo tauri dev` o `cargo tauri build` para incluir el sidecar. |
| Un dominio o canal aparece bloqueado por tu operadora | Abre **Ajustes → Diagnóstico** dentro de la app para comprobar la resolución DNS local frente a **DNS-over-HTTPS**; el motor en Rust conecta directamente por IP resuelta con SNI real. |
| La app compilada no abre en un PC antiguo | El instalador incluye el bootstrapper de **Microsoft Edge WebView2 Runtime**; asegúrate de ejecutar el instalador `.exe`/`.msi` generado en `bundle/` o instalar WebView2 Runtime si usas el `.exe` suelto. |

---

## Contribuir

Antes de enviar cambios:

1. Verifica que `node --test tests/ui-regression.test.js` pase sin errores.
2. Verifica que los archivos JS/MJS pasen `npm run lint`.
3. Respeta las zonas protegidas descritas en [`AGENTS.md`](AGENTS.md) (flujo de reproducción, **Modo Fluido**, normalización HLS y evasión DoH/SNI).

---

## Aviso legal y licencia

- Proyecto **no oficial**, sin afiliación con marcas comerciales ni plataformas externas. No aloja ni distribuye contenido audiovisual.
- No elude DRM ni sistemas de autenticación privados; opera sobre las fuentes configuradas y listas públicas añadidas por el usuario.
- El binario **FFmpeg** se redistribuye conforme a **GPLv3** (ver licencia en [`webos/services/com.webosflux.xuptertv.fidelity.service/ffmpeg-LICENSE.txt`](webos/services/com.webosflux.xuptertv.fidelity.service/ffmpeg-LICENSE.txt)).
- El código propio de este repositorio se distribuye bajo licencia **MIT** (ver [`LICENSE`](LICENSE)) y las atribuciones adicionales en [`THIRD_PARTY.md`](THIRD_PARTY.md).
