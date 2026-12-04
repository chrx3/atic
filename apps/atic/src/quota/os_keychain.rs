//! Lectura de contraseñas genéricas del llavero nativo.
//!
//! Los CLIs de macOS (Claude Code, `agy`, `cursor-agent`) ya no dejan el
//! token en un JSON de `~`: lo guardan en el llavero. En Windows `agy` usa
//! el Administrador de credenciales (go-keyring: `TargetName` =
//! `<service>:<account>`), que se maneja aquí con `CredReadW`/`CredWriteW`/
//! `CredDeleteW`.

/// Lee una entrada genérica `service`/`account`. `None` si no está o no aplica.
pub fn generic_password(service: &str, account: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos_generic_password(service, account)
    }
    #[cfg(windows)]
    {
        windows_generic_password(service, account)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (service, account);
        None
    }
}

/// Sobrescribe la entrada (la crea si no estaba).
pub fn set_generic_password(service: &str, account: &str, secret: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos_set_generic_password(service, account, secret)
    }
    #[cfg(windows)]
    {
        windows_set_generic_password(service, account, secret)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (service, account, secret);
        Err(crate::i18n::t("pill.quota.keychain.unsupported").into())
    }
}

/// Borra una entrada (`Ok` si no estaba). Para rotar cuentas de agy.
pub fn delete_generic_password(service: &str, account: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos_delete_generic_password(service, account)
    }
    #[cfg(windows)]
    {
        windows_delete_generic_password(service, account)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (service, account);
        Err(crate::i18n::t("pill.quota.keychain.unsupported").into())
    }
}

#[cfg(target_os = "macos")]
fn macos_generic_password(service: &str, account: &str) -> Option<String> {
    let out = std::process::Command::new("security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

#[cfg(target_os = "macos")]
fn macos_delete_generic_password(service: &str, account: &str) -> Result<(), String> {
    let status = std::process::Command::new("security")
        .args(["delete-generic-password", "-s", service, "-a", account])
        .output()
        .map_err(|e| crate::i18n::tf("pill.quota.keychain.writeFailed", &[("e", &e)]))?;
    if status.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&status.stderr).into_owned();
        // No estaba: no es un fallo para quien rota cuentas.
        if err.contains("could not be found") {
            return Ok(());
        }
        Err(crate::i18n::t("pill.quota.keychain.rejected").into())
    }
}

#[cfg(target_os = "macos")]
fn macos_set_generic_password(service: &str, account: &str, secret: &str) -> Result<(), String> {
    let status = std::process::Command::new("security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            service,
            "-a",
            account,
            "-w",
            secret,
        ])
        .status()
        .map_err(|e| crate::i18n::tf("pill.quota.keychain.writeFailed", &[("e", &e)]))?;
    if status.success() {
        Ok(())
    } else {
        Err(crate::i18n::t("pill.quota.keychain.rejected").into())
    }
}

/// Tope del blob de una credencial de Windows (`CRED_MAX_CREDENTIAL_BLOB_SIZE`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
const WINDOWS_MAX_BLOB_BYTES: usize = 5 * 512;

/// El `TargetName` con que go-keyring (el del `agy`) guarda `service`/`account`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn credential_target(service: &str, account: &str) -> String {
    format!("{service}:{account}")
}

/// ¿El blob es texto UTF-16LE? Los UTF-8 de verdad no llevan bytes en cero.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn blob_is_utf16(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes.len() % 2 == 0 && bytes.contains(&0) && utf16_units(bytes).is_some_and(|u| String::from_utf16(&u).is_ok())
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn utf16_units(bytes: &[u8]) -> Option<Vec<u16>> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    Some(bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
}

/// El texto de un blob (UTF-8 o UTF-16LE), recortado. `None` si queda vacío o no es texto.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn decode_blob(bytes: &[u8]) -> Option<String> {
    let text = if blob_is_utf16(bytes) { String::from_utf16(&utf16_units(bytes)?).ok()? } else { String::from_utf8(bytes.to_vec()).ok()? };
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Los bytes que se guardan: UTF-8, o UTF-16LE si la entrada que se reemplaza ya lo era.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn encode_blob(secret: &str, utf16: bool) -> Vec<u8> {
    if utf16 {
        secret.encode_utf16().flat_map(u16::to_le_bytes).collect()
    } else {
        secret.as_bytes().to_vec()
    }
}

#[cfg(windows)]
fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Los bytes crudos de la credencial `target` (genérica). `None` si no está.
#[cfg(windows)]
fn windows_read_blob(target: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC};

    let target = wide_nul(target);
    unsafe {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 || cred.is_null() {
            return None;
        }
        let c = &*cred;
        let blob = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
        };
        CredFree(cred as *const _);
        Some(blob)
    }
}

#[cfg(windows)]
fn windows_generic_password(service: &str, account: &str) -> Option<String> {
    decode_blob(&windows_read_blob(&credential_target(service, account))?)
}

#[cfg(windows)]
fn windows_set_generic_password(service: &str, account: &str, secret: &str) -> Result<(), String> {
    use windows_sys::Win32::Security::Credentials::{CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC};

    let target_name = credential_target(service, account);
    let utf16 = windows_read_blob(&target_name).is_some_and(|old| blob_is_utf16(&old));
    let mut blob = encode_blob(secret, utf16);
    if blob.len() > WINDOWS_MAX_BLOB_BYTES {
        return Err(crate::i18n::tf("pill.quota.keychain.writeFailed", &[("e", &"credencial demasiado grande")]));
    }
    let mut target = wide_nul(&target_name);
    let mut user = wide_nul(account);
    let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
    cred.Type = CRED_TYPE_GENERIC;
    cred.TargetName = target.as_mut_ptr();
    cred.UserName = user.as_mut_ptr();
    cred.CredentialBlobSize = blob.len() as u32;
    cred.CredentialBlob = blob.as_mut_ptr();
    cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
    if unsafe { CredWriteW(&cred, 0) } == 0 {
        return Err(crate::i18n::t("pill.quota.keychain.rejected").into());
    }
    Ok(())
}

#[cfg(windows)]
fn windows_delete_generic_password(service: &str, account: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    let target = wide_nul(&credential_target(service, account));
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
        return Ok(());
    }
    // No estaba: no es un fallo para quien rota cuentas.
    if unsafe { GetLastError() } == ERROR_NOT_FOUND {
        return Ok(());
    }
    Err(crate::i18n::t("pill.quota.keychain.rejected").into())
}

/// Cuenta con la que Claude Code guarda el OAuth en macOS: el usuario de la sesión.
pub fn claude_keychain_account() -> Option<String> {
    std::env::var("USER")
        .ok()
        .or_else(|| std::env::var("USERNAME").ok())
        .filter(|s| !s.trim().is_empty())
}

pub const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// La entrada del llavero de una cuenta de Claude con carpeta propia. Claude Code, con
/// `CLAUDE_CONFIG_DIR` puesto, guarda la sesión en `Claude Code-credentials-<8 hex>`, con los
/// primeros 8 hex del sha256 de la ruta tal como va en la variable (comprobado el 2026-12-03 con
/// Claude Code 2.1.335). `None` fuera de macOS: ahí la sesión va en `<carpeta>/.credentials.json`.
pub fn claude_keychain_service_for(dir: &std::path::Path) -> Option<String> {
    let hex = sha256_hex(dir.to_string_lossy().as_bytes())?;
    Some(format!("{CLAUDE_KEYCHAIN_SERVICE}-{}", &hex[..8]))
}

#[cfg(target_os = "macos")]
fn sha256_hex(data: &[u8]) -> Option<String> {
    // CommonCrypto viene con macOS: sin agregar una dependencia solo para esto.
    unsafe extern "C" {
        fn CC_SHA256(data: *const std::ffi::c_void, len: u32, md: *mut u8) -> *mut u8;
    }
    let len = u32::try_from(data.len()).ok()?;
    let mut out = [0u8; 32];
    unsafe { CC_SHA256(data.as_ptr().cast(), len, out.as_mut_ptr()) };
    Some(out.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(not(target_os = "macos"))]
fn sha256_hex(_data: &[u8]) -> Option<String> {
    None
}
pub const AGY_KEYCHAIN_SERVICE: &str = "gemini";
pub const AGY_KEYCHAIN_ACCOUNT: &str = "antigravity";
pub const CURSOR_KEYCHAIN_SERVICE: &str = "cursor-access-token";
pub const CURSOR_KEYCHAIN_ACCOUNT: &str = "cursor-user";

#[cfg(all(test, target_os = "macos"))]
mod sha_tests {
    #[test]
    fn el_nombre_del_llavero_de_una_carpeta_es_el_de_claude_code() {
        // sha256("abc") = ba7816bf…: la entrada queda con sus primeros 8 hex.
        assert_eq!(super::claude_keychain_service_for(std::path::Path::new("abc")).as_deref(), Some("Claude Code-credentials-ba7816bf"));
    }
}

#[cfg(test)]
mod blob_tests {
    use super::*;

    #[test]
    fn el_target_es_servicio_dos_puntos_cuenta() {
        assert_eq!(credential_target(AGY_KEYCHAIN_SERVICE, AGY_KEYCHAIN_ACCOUNT), "gemini:antigravity");
        assert_eq!(credential_target("atic-agy", "atic:agy:trabajo"), "atic-agy:atic:agy:trabajo");
    }

    #[test]
    fn utf8_ida_y_vuelta() {
        let bytes = encode_blob("go-keyring-base64:eyJhIjoiw7EifQ==", false);
        assert!(!blob_is_utf16(&bytes));
        assert_eq!(decode_blob(&bytes).as_deref(), Some("go-keyring-base64:eyJhIjoiw7EifQ=="));
    }

    #[test]
    fn utf16_ida_y_vuelta_y_se_detecta() {
        let bytes = encode_blob("{\"token\":\"ñ\"}", true);
        assert!(blob_is_utf16(&bytes));
        assert_eq!(decode_blob(&bytes).as_deref(), Some("{\"token\":\"ñ\"}"));
    }

    #[test]
    fn el_blob_se_recorta_y_vacio_es_none() {
        assert_eq!(decode_blob(b"  abc\r\n").as_deref(), Some("abc"));
        assert_eq!(decode_blob(b""), None);
        assert_eq!(decode_blob(b"   "), None);
        assert_eq!(decode_blob(&encode_blob(" ", true)), None);
    }

    #[test]
    fn un_blob_que_no_es_texto_es_none() {
        assert_eq!(decode_blob(&[0xff, 0xfe, 0xfd]), None);
    }

    #[test]
    fn el_tope_de_windows_es_el_del_sistema() {
        assert_eq!(WINDOWS_MAX_BLOB_BYTES, 2560);
    }
}
