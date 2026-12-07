use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyInit};
use des::TdesEde3;
use md5::{Digest, Md5};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use uuid::Uuid;

type TdesEcbEnc = ecb::Encryptor<TdesEde3>;
type TdesEcbDec = ecb::Decryptor<TdesEde3>;

pub const KEY_HEX: &str = "db5ddfdb869cff5e1beffe1cd37fdadb4f7fdfcdde69dd5b";

pub const DEFAULT_HOSTS: &[&str] = &[
    "edastu.udigkkrc.com",
    "brkhzs.udigkkrc.com",
    "mptec.dhkrxuzcy.com",
    "ftmrmy.jdfey0cd.com",
    "fuxok.nguvmqhpk.com",
    "eajmnp.hcgv1dt8.com",
    "hinumz.a878kkoyc.com",
    "krdwvd.swcaw7qx.com",
    "osuhk.m3x8o50te.com",
    "oogoy.f30c96w8.com",
];

pub const PORTAL_CODE: &str = "masnew";
pub const APP_ID: &str = "com.android.msandroid";
pub const APK_VERSION: &str = "49920";
pub const SPKG_VER: &str = "2024-12-06 10:43:45_33_13_";
pub const CLIENT_META_SALT: &str = "213f24ac-14b7-4c03-a209-383ead1b014f";
pub const SNTOKEN_SALT: &str = "ntFT65w6itH!lHCPw7D=@qnsFC5adD28";
pub const USER_AGENT: &str = "okhttp/3.12.12";
pub const UA_CDN: &str = "Ranger/4.9.4-17294ac0";
pub const FIXED_MAC: &str = "02:00:00:00:00:00";
pub const FIXED_RESERVE1: &str = "583442714b345572434a4d5769637461545a735936413d3d";
pub const FIXED_DRM_ID: &str = "0iSGEyv2EqiS/nqI/I3hqdu12irw5Q3/uqrWvRFx9bM=";

pub fn root_code_for(root: &str) -> (&'static str, &'static str, &'static str) {
    match root {
        "featured" => ("featured", "masnew_featured", "destacado"),
        "series" => ("series", "masnew_series", "serie"),
        "anime" => ("anime", "masnew_anime", "anime"),
        "kids" => ("kids", "masnew_kids", "infantil"),
        "free" => ("free", "masnew_free", "gratis"),
        _ => ("movies", "masnew_movies", "pelicula"),
    }
}

pub fn md5_hex(input: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(input);
    hex::encode(hasher.finalize())
}

pub fn encrypt_body(json_utf8: &str) -> Result<String, String> {
    let key = hex::decode(KEY_HEX).map_err(|e| format!("KEY_HEX invalida: {}", e))?;
    let enc = TdesEcbEnc::new_from_slices(&key)
        .map_err(|e| format!("3DES init error: {}", e))?;
    let encrypted = enc.encrypt_padded_vec_mut::<Pkcs7>(json_utf8.as_bytes());
    let b64 = B64.encode(&encrypted);
    Ok(hex::encode(b64.as_bytes()))
}

pub fn decrypt_blob(hex_blob: &str) -> Result<String, String> {
    let key = hex::decode(KEY_HEX).map_err(|e| format!("KEY_HEX invalida: {}", e))?;
    let b64_bytes = hex::decode(hex_blob.trim())
        .map_err(|e| format!("hex decode error: {}", e))?;
    let b64_str = String::from_utf8(b64_bytes)
        .map_err(|e| format!("base64 ascii error: {}", e))?;
    let cipher_bytes = B64
        .decode(b64_str.trim())
        .map_err(|e| format!("base64 decode error: {}", e))?;
    let dec = TdesEcbDec::new_from_slices(&key)
        .map_err(|e| format!("3DES dec init error: {}", e))?;
    let plain = dec
        .decrypt_padded_vec_mut::<Pkcs7>(&cipher_bytes)
        .map_err(|e| format!("3DES padding error: {}", e))?;
    String::from_utf8(plain).map_err(|e| format!("UTF-8 decode error: {}", e))
}

pub fn build_portal_headers(host: &str) -> HeaderMap {
    let trace_id = Uuid::new_v4().to_string();
    let client_meta = md5_hex(format!("{}{}", trace_id, CLIENT_META_SALT).as_bytes());

    let mut headers = HeaderMap::new();
    let pairs = [
        ("apk", APP_ID),
        ("apkVer", APK_VERSION),
        ("spkgVer", SPKG_VER),
        ("X-Request-Trace", trace_id.as_str()),
        ("X-Client-Meta", client_meta.as_str()),
        ("User-Agent", USER_AGENT),
        ("Content-Type", "application/json;charset=utf-8"),
        ("Host", host),
    ];

    for (k, v) in pairs {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    headers
}

// Implementacion exacta de signO3 de magis.js (variante MD5 con permutacion en ronda 1 y LIVE_SALT)
const LIVE_K: [u32; 64] = [
    3614090360, 3905402710, 606105819, 3250441966, 4118548399, 1200080426, 2821735955, 4249261313,
    1770035416, 2336552879, 4294925233, 2304563134, 1804603682, 4254626195, 2792965006, 1236535329,
    4129170786, 3225465664, 643717713, 3921069994, 3593408605, 38016083, 3634488961, 3889429448,
    568446438, 3275163606, 4107603335, 1163531501, 2850285829, 4243563512, 1735328473, 2368359562,
    4294588738, 2272392833, 1839030562, 4259657740, 2763975236, 1272893353, 4139469664, 3200236656,
    681279174, 3936430074, 3564056709, 76029189, 3654602809, 3871185381, 530742520, 3299628645,
    4096336452, 1126891415, 2878612391, 4237533241, 1700485571, 2399980690, 4293706877, 2240044497,
    1873313359, 4264355552, 2734768916, 1309151649, 4149444226, 3174756917, 765973179, 3951481745,
];

const LIVE_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const LIVE_ROUND1: [usize; 16] = [10, 11, 12, 13, 14, 15, 6, 7, 8, 9, 0, 1, 2, 3, 4, 5];

const LIVE_SALT: [u8; 21] = [
    115, 97, 108, 116, 51, 51, 51, 51, 61, 52, 152, 13, 10, 21, 50, 201, 195, 130, 23, 8, 192,
];

fn live_digest_hex(data: &[u8]) -> String {
    let mut state: [u32; 4] = [1732584193, 4023233417, 2562383102, 271733878];
    let len = data.len();
    let pad_zeros = (56usize.wrapping_sub((len + 1) % 64) + 64) % 64;
    let total_len = len + 1 + pad_zeros + 8;
    let mut buf = vec![0u8; total_len];
    buf[..len].copy_from_slice(data);
    buf[len] = 0x80;

    let bit_len = (len as u64).wrapping_mul(8);
    buf[total_len - 8..total_len].copy_from_slice(&bit_len.to_le_bytes());

    let mut g_idx = [0usize; 64];
    for i in 0..64 {
        g_idx[i] = if i < 16 {
            LIVE_ROUND1[i]
        } else if i < 32 {
            (5 * i + 1) % 16
        } else if i < 48 {
            (3 * i + 5) % 16
        } else {
            (7 * i) % 16
        };
    }

    for chunk in buf.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            let off = i * 4;
            m[i] = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (state[0], state[1], state[2], state[3]);
        for i in 0..64 {
            let f = if i < 16 {
                (b & c) | (!b & d)
            } else if i < 32 {
                (d & b) | (!d & c)
            } else if i < 48 {
                b ^ c ^ d
            } else {
                c ^ (b | !d)
            };
            let temp = f
                .wrapping_add(a)
                .wrapping_add(LIVE_K[i])
                .wrapping_add(m[g_idx[i]]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(temp.rotate_left(LIVE_S[i]));
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in state {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{:02x}", byte));
        }
    }
    out
}

pub fn sign_o3(token: &str, start_moment: u64) -> String {
    let prefix = format!(
        "token={}&sign2_method=sign_o3&instance=0&start_moment={}",
        token, start_moment
    );
    let mut payload = Vec::with_capacity(prefix.len() + LIVE_SALT.len());
    payload.extend_from_slice(prefix.as_bytes());
    payload.extend_from_slice(&LIVE_SALT);
    live_digest_hex(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_3des_ecb_pkcs7() {
        let sample = r#"{"portalCode":"masnew","pageNum":1}"#;
        let encrypted = encrypt_body(sample).expect("encrypt");
        let decrypted = decrypt_blob(&encrypted).expect("decrypt");
        assert_eq!(decrypted, sample);
    }

    #[test]
    fn sign_o3_is_32_hex_chars() {
        let sig = sign_o3("0123456789abcdef0123456789abcdef", 1700000000000);
        assert_eq!(sig.len(), 32);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
