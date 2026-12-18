use crate::{
    config::{nonempty, normalize_proxy, Antigravity},
    storage::{self, Snapshot, ANTIGRAVITY_CREDENTIAL},
};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::PathBuf;

/// Antigravity 桌面版与 agy CLI（1.6 起的统一登录）共用的系统密钥环服务与账号名（`zalando/go-keyring` 约定）。
/// Windows 凭据管理器中对应 `TargetName = "gemini:antigravity-unified"`、`UserName = "antigravity-unified"`。
pub const KEYRING_SERVICE: &str = "gemini";
pub const KEYRING_USER: &str = "antigravity-unified";

/// 可替换的 Antigravity 凭据存储接口；测试和隔离目录必须使用文件或假实现，禁止触碰真实凭据管理器。
pub trait CredentialBackend: Send + Sync {
    fn read(&self) -> Result<Option<Vec<u8>>>;
    fn write(&self, bytes: Option<&[u8]>) -> Result<()>;
}

/// 隔离目录文件后端：供测试、`--root` 与 `ACS_ANTIGRAVITY_DIR` 自动化使用。
pub struct FileCredentialBackend(pub PathBuf);
impl CredentialBackend for FileCredentialBackend {
    fn read(&self) -> Result<Option<Vec<u8>>> {
        storage::read(&self.0)
    }
    fn write(&self, bytes: Option<&[u8]>) -> Result<()> {
        storage::write(&self.0, bytes)?;
        #[cfg(unix)]
        if bytes.is_some() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// 系统密钥环后端：Windows 凭据管理器 / macOS Keychain / Linux secret-tool。
pub struct SystemCredentialBackend;
impl CredentialBackend for SystemCredentialBackend {
    fn read(&self) -> Result<Option<Vec<u8>>> {
        system_read()
    }
    fn write(&self, bytes: Option<&[u8]>) -> Result<()> {
        system_write(bytes)
    }
}

#[cfg(windows)]
mod platform {
    use super::{KEYRING_SERVICE, KEYRING_USER};
    use anyhow::{bail, Context, Result};
    use std::ffi::c_void;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: i32 = 1168;
    const MAX_CREDENTIAL_BLOB: usize = 2560;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct CredentialW {
        flags: u32,
        r#type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: FileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(
            target_name: *const u16,
            r#type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
        fn CredDeleteW(target_name: *const u16, r#type: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }
    fn target_name() -> String {
        format!("{KEYRING_SERVICE}:{KEYRING_USER}")
    }

    pub(super) fn read() -> Result<Option<Vec<u8>>> {
        let target = wide(&target_name());
        let mut ptr: *mut CredentialW = std::ptr::null_mut();
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
                return Ok(None);
            }
            return Err(err).context("读取 Windows 凭据管理器中的 Antigravity 凭据失败");
        }
        let bytes = unsafe {
            let cred = &*ptr;
            let len = cred.credential_blob_size as usize;
            let slice = if len == 0 || cred.credential_blob.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(cred.credential_blob, len)
            };
            let out = slice.to_vec();
            CredFree(ptr.cast());
            out
        };
        Ok(Some(bytes))
    }

    pub(super) fn write(bytes: Option<&[u8]>) -> Result<()> {
        let mut target = wide(&target_name());
        let Some(bytes) = bytes else {
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
                    return Ok(());
                }
                return Err(err).context("清除 Windows 凭据管理器中的 Antigravity 凭据失败");
            }
            return Ok(());
        };
        if bytes.len() > MAX_CREDENTIAL_BLOB {
            bail!(
                "Antigravity 凭据体积超过 Windows 凭据管理器上限（{} 字节）",
                MAX_CREDENTIAL_BLOB
            );
        }
        let mut user = wide(KEYRING_USER);
        let mut blob = bytes.to_vec();
        let cred = CredentialW {
            flags: 0,
            r#type: CRED_TYPE_GENERIC,
            target_name: target.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            last_written: FileTime { low: 0, high: 0 },
            credential_blob_size: blob.len() as u32,
            credential_blob: if blob.is_empty() {
                std::ptr::null_mut()
            } else {
                blob.as_mut_ptr()
            },
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: std::ptr::null_mut(),
            target_alias: std::ptr::null_mut(),
            user_name: user.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error())
                .context("写入 Windows 凭据管理器中的 Antigravity 凭据失败");
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{
        decode_go_keyring, decode_hex, encode_go_keyring, encode_hex, KEYRING_SERVICE, KEYRING_USER,
    };
    use anyhow::{bail, Context, Result};
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    const ERR_SEC_ITEM_NOT_FOUND: i32 = 44;

    pub(super) fn read() -> Result<Option<Vec<u8>>> {
        let output = Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                KEYRING_SERVICE,
                "-a",
                KEYRING_USER,
                "-w",
            ])
            .output()
            .context("调用 macOS Keychain 读取 Antigravity 凭据失败")?;
        if !output.status.success() {
            if output.status.code() == Some(ERR_SEC_ITEM_NOT_FOUND)
                || String::from_utf8_lossy(&output.stderr).contains("could not be found")
            {
                return Ok(None);
            }
            bail!(
                "读取 macOS Keychain 中的 Antigravity 凭据失败（退出码 {:?}）",
                output.status.code()
            );
        }
        let raw = std::str::from_utf8(&output.stdout)
            .context("macOS Keychain 返回非 UTF-8 数据")?
            .trim_end_matches(['\r', '\n']);
        // `security -w` 遇到不可打印字节时输出十六进制，先还原为存储原文。
        let stored = match decode_hex(raw).and_then(|b| String::from_utf8(b).ok()) {
            Some(text) if text.starts_with('{') || text.starts_with("go-keyring-") => text,
            _ => raw.to_owned(),
        };
        decode_go_keyring(&stored).map(Some)
    }

    pub(super) fn write(bytes: Option<&[u8]>) -> Result<()> {
        let Some(bytes) = bytes else {
            let output = Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    KEYRING_SERVICE,
                    "-a",
                    KEYRING_USER,
                ])
                .output()
                .context("调用 macOS Keychain 删除 Antigravity 凭据失败")?;
            if !output.status.success()
                && output.status.code() != Some(ERR_SEC_ITEM_NOT_FOUND)
                && !String::from_utf8_lossy(&output.stderr).contains("could not be found")
            {
                bail!(
                    "清除 macOS Keychain 中的 Antigravity 凭据失败（退出码 {:?}）",
                    output.status.code()
                );
            }
            return Ok(());
        };
        // 通过 stdin 传入十六进制载荷，避免凭据出现在进程参数列表。
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("启动 macOS Keychain 交互进程失败")?;
        {
            let stdin = child.stdin.as_mut().context("无法打开 security stdin")?;
            writeln!(
                stdin,
                "add-generic-password -U -s {KEYRING_SERVICE} -a {KEYRING_USER} -X {}",
                encode_hex(encode_go_keyring(bytes).as_bytes())
            )?;
        }
        let status = child.wait()?;
        if !status.success() {
            bail!(
                "写入 macOS Keychain 中的 Antigravity 凭据失败（退出码 {:?}）",
                status.code()
            );
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{CredentialBackend, FileCredentialBackend, KEYRING_SERVICE, KEYRING_USER};
    use anyhow::{bail, Context, Result};
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    /// 无可用 Secret Service 时 agy 使用的文件回退存储（明文 JSON，权限 0600）。
    fn token_file() -> Result<FileCredentialBackend> {
        let home = dirs::home_dir().context("无法确定用户主目录")?;
        Ok(FileCredentialBackend(home.join(
            ".gemini/antigravity-cli/antigravity-oauth-token-unified",
        )))
    }

    fn keyring_usable() -> bool {
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
            && Command::new("secret-tool")
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok()
    }

    /// 与 agy 一致：回退文件已存在或系统密钥环不可用时读写文件，否则使用 Secret Service。
    pub(super) fn read() -> Result<Option<Vec<u8>>> {
        let file = token_file()?;
        if file.0.exists() || !keyring_usable() {
            return file.read();
        }
        keyring_read()
    }

    pub(super) fn write(bytes: Option<&[u8]>) -> Result<()> {
        let file = token_file()?;
        if file.0.exists() || !keyring_usable() {
            return file.write(bytes);
        }
        keyring_write(bytes)
    }

    fn keyring_unavailable_error() -> anyhow::Error {
        anyhow::anyhow!(
            "Linux 系统凭据服务（secret-tool / D-Bus Secret Service）不可用；请安装 libsecret-tools 并启用桌面密钥环，或通过 ACS_ANTIGRAVITY_DIR 指定隔离目录"
        )
    }

    fn keyring_read() -> Result<Option<Vec<u8>>> {
        let output = match Command::new("secret-tool")
            .args([
                "lookup",
                "service",
                KEYRING_SERVICE,
                "username",
                KEYRING_USER,
            ])
            .output()
        {
            Ok(out) => out,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("调用 secret-tool 读取 Antigravity 凭据失败"),
        };
        if !output.status.success() {
            if output.stdout.is_empty() {
                return Ok(None);
            }
            bail!(
                "读取 Linux Secret Service 中的 Antigravity 凭据失败（退出码 {:?}）",
                output.status.code()
            );
        }
        if output.stdout.is_empty() {
            return Ok(None);
        }
        Ok(Some(output.stdout))
    }

    fn keyring_write(bytes: Option<&[u8]>) -> Result<()> {
        let Some(bytes) = bytes else {
            let status = Command::new("secret-tool")
                .args([
                    "clear",
                    "service",
                    KEYRING_SERVICE,
                    "username",
                    KEYRING_USER,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        keyring_unavailable_error()
                    } else {
                        anyhow::Error::from(e).context("调用 secret-tool 清除 Antigravity 凭据失败")
                    }
                })?;
            if !status.success() {
                bail!(
                    "清除 Linux Secret Service 中的 Antigravity 凭据失败（退出码 {:?}）",
                    status.code()
                );
            }
            return Ok(());
        };
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label=Antigravity",
                "service",
                KEYRING_SERVICE,
                "username",
                KEYRING_USER,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    keyring_unavailable_error()
                } else {
                    anyhow::Error::from(e).context("调用 secret-tool 写入 Antigravity 凭据失败")
                }
            })?;
        {
            let stdin = child.stdin.as_mut().context("无法打开 secret-tool stdin")?;
            stdin.write_all(bytes)?;
        }
        let status = child.wait()?;
        if !status.success() {
            bail!(
                "写入 Linux Secret Service 中的 Antigravity 凭据失败（退出码 {:?}）",
                status.code()
            );
        }
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use anyhow::{bail, Result};
    pub(super) fn read() -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    pub(super) fn write(_bytes: Option<&[u8]>) -> Result<()> {
        bail!("当前平台不支持 Antigravity 系统凭据存储")
    }
}

fn system_read() -> Result<Option<Vec<u8>>> {
    platform::read()
}
fn system_write(bytes: Option<&[u8]>) -> Result<()> {
    platform::write(bytes)
}

#[cfg(any(target_os = "macos", test))]
fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn decode_hex(raw: &str) -> Option<Vec<u8>> {
    let (pairs, rem) = raw.as_bytes().as_chunks::<2>();
    if pairs.is_empty() || !rem.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        let hi = (hi as char).to_digit(16)?;
        let lo = (lo as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(any(target_os = "macos", test))]
const GO_KEYRING_BASE64: &str = "go-keyring-base64:";
#[cfg(any(target_os = "macos", test))]
const GO_KEYRING_HEX: &str = "go-keyring-encoded:";

/// 解码 go-keyring 在 macOS Keychain 中的存储格式：`go-keyring-base64:` 为标准 base64，
/// 旧版 `go-keyring-encoded:` 为十六进制，无前缀时按原文处理。
#[cfg(any(target_os = "macos", test))]
fn decode_go_keyring(raw: &str) -> Result<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    if let Some(body) = raw.strip_prefix(GO_KEYRING_BASE64) {
        return STANDARD
            .decode(body)
            .map_err(|_| anyhow::anyhow!("Antigravity 凭据的 go-keyring base64 编码无效"));
    }
    if let Some(body) = raw.strip_prefix(GO_KEYRING_HEX) {
        return decode_hex(body)
            .ok_or_else(|| anyhow::anyhow!("Antigravity 凭据的 go-keyring 十六进制编码无效"));
    }
    Ok(raw.as_bytes().to_vec())
}

/// 按 go-keyring 当前写入格式编码，保证 Antigravity 与 agy 能读回 acs 恢复的凭据。
#[cfg(any(target_os = "macos", test))]
fn encode_go_keyring(bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!("{GO_KEYRING_BASE64}{}", STANDARD.encode(bytes))
}

pub fn valid_tokens(cred: &Value) -> bool {
    let token = &cred["token"];
    nonempty(&token["access_token"]) && nonempty(&token["refresh_token"])
}

fn has_partial_tokens(cred: &Value) -> bool {
    let token = &cred["token"];
    token.is_object() && (nonempty(&token["access_token"]) ^ nonempty(&token["refresh_token"]))
}

/// 解析凭据 JSON，错误消息严禁回显原始字节或令牌。
fn parse_credential(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("Antigravity 凭据不是有效 UTF-8"))?
        .trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    let v: Value = serde_json::from_str(text)
        .map_err(|_| anyhow::anyhow!("Antigravity 凭据 JSON 格式无效"))?;
    if !v.is_object() {
        bail!("Antigravity 凭据必须是 JSON 对象")
    }
    Ok(v)
}

fn email_of(cred: &Value) -> Option<String> {
    cred["id_token_email"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn capture(mut config: Antigravity, baseline: &Snapshot) -> Result<Antigravity> {
    config.validate()?;
    let Some(bytes) = &baseline[ANTIGRAVITY_CREDENTIAL] else {
        clear_selected_auth(&mut config);
        return Ok(config);
    };
    let cred = parse_credential(bytes)?;
    if cred.is_null() {
        clear_selected_auth(&mut config);
        return Ok(config);
    }
    if has_partial_tokens(&cred) {
        bail!("Antigravity 官方凭据不完整，请先在 Antigravity 桌面版或 agy CLI 中重新登录")
    }
    if !valid_tokens(&cred) {
        clear_selected_auth(&mut config);
        return Ok(config);
    }
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("Antigravity 凭据不是有效 UTF-8"))?
        .to_owned();
    let email = email_of(&cred);
    let account_id = email.as_deref().map(|e| e.to_ascii_lowercase());
    let index = account_id
        .as_deref()
        .and_then(|id| {
            config
                .official_accounts
                .iter()
                .position(|p| p.account_id.as_deref() == Some(id))
        })
        .or_else(|| {
            config
                .official_accounts
                .iter()
                .position(|p| p.id == config.selected_official && p.account_id.is_none())
        });
    let Some(i) = index else {
        return Ok(config);
    };
    let p = &mut config.official_accounts[i];
    p.account_id = account_id;
    p.email = email;
    p.official_auth = Some(raw);
    config.selected_official = p.id.clone();
    Ok(config)
}

fn clear_selected_auth(config: &mut Antigravity) {
    let selected = config.selected_official.clone();
    if let Some(p) = config
        .official_accounts
        .iter_mut()
        .find(|p| p.id == selected)
    {
        p.official_auth = None;
    }
}

pub fn apply(
    after: &mut Snapshot,
    baseline: &Snapshot,
    draft: &mut Antigravity,
    check_not_running: &dyn Fn() -> Result<()>,
) -> Result<()> {
    draft.proxy_url = normalize_proxy(&draft.proxy_url)?;
    draft.validate()?;
    if draft.official_accounts.is_empty() {
        return Ok(());
    }
    adopt_unowned_credential(draft, baseline)?;
    let selected = draft.selected_official.clone();
    let target = draft
        .official_accounts
        .iter_mut()
        .find(|p| p.id == selected)
        .context("请先添加并选择 Antigravity 官方账号")?;
    let desired = match &target.official_auth {
        Some(raw) => {
            let mut cred = parse_credential(raw.as_bytes())?;
            if !valid_tokens(&cred) {
                bail!("Antigravity 官方凭据不完整，请先重新登录或核对凭据存储")
            }
            // 统一登录槽位只接受带 `unified: true` 的凭据；缺少该标记时 agy 会把它迁回旧槽位并删除统一槽位。
            if cred["unified"] != Value::Bool(true) {
                cred["unified"] = Value::Bool(true);
                target.official_auth = Some(cred.to_string());
            }
            target
                .official_auth
                .as_ref()
                .map(|raw| raw.as_bytes().to_vec())
        }
        None => None,
    };
    if desired != baseline[ANTIGRAVITY_CREDENTIAL] {
        check_not_running()?;
    }
    after[ANTIGRAVITY_CREDENTIAL] = desired;
    Ok(())
}

/// 活动凭据有效且不属于任何已保存账号时，归属到当前选中的未登录账号，
/// 避免首次添加账号时把尚未入库的唯一登录态清空。
fn adopt_unowned_credential(draft: &mut Antigravity, baseline: &Snapshot) -> Result<()> {
    let Some(bytes) = &baseline[ANTIGRAVITY_CREDENTIAL] else {
        return Ok(());
    };
    let cred = parse_credential(bytes)?;
    if cred.is_null() || !valid_tokens(&cred) {
        return Ok(());
    }
    let email = email_of(&cred);
    let account_id = email.as_deref().map(str::to_ascii_lowercase);
    let owned = draft.official_accounts.iter().any(|p| {
        p.official_auth.as_deref().map(str::as_bytes) == Some(bytes.as_slice())
            || (account_id.is_some() && p.account_id == account_id)
    });
    if owned {
        return Ok(());
    }
    let selected = draft.selected_official.clone();
    let Some(p) = draft
        .official_accounts
        .iter_mut()
        .find(|p| p.id == selected && p.account_id.is_none() && p.official_auth.is_none())
    else {
        return Ok(());
    };
    p.account_id = account_id;
    p.email = email;
    p.official_auth = Some(
        std::str::from_utf8(bytes)
            .map_err(|_| anyhow::anyhow!("Antigravity 凭据不是有效 UTF-8"))?
            .to_owned(),
    );
    Ok(())
}

pub fn launch_check(baseline: &Snapshot, config: &Antigravity) -> Result<()> {
    normalize_proxy(&config.proxy_url)?;
    if let Some(bytes) = &baseline[ANTIGRAVITY_CREDENTIAL] {
        let cred = parse_credential(bytes)?;
        if !cred.is_null() && has_partial_tokens(&cred) {
            bail!("Antigravity 官方凭据不完整，请先重新登录或重新保存配置")
        }
    }
    if let Some(selected) = config.selected() {
        let expected = selected.official_auth.as_deref().map(str::as_bytes);
        if baseline[ANTIGRAVITY_CREDENTIAL].as_deref() != expected {
            bail!("Antigravity 活动凭据与当前选中账号不一致，请先保存配置")
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{storage::TARGETS, Profile};
    use serde_json::json;

    fn sample_cred(email: &str, access: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "token": {
                "access_token": access,
                "token_type": "Bearer",
                "refresh_token": "example-refresh-token",
                "expiry": "2026-12-04T12:00:00Z",
                "expires_in": 3599
            },
            "auth_method": "consumer",
            "id_token_email": email,
            "unified": true,
            "writer_id": "vnd_example"
        }))
        .unwrap()
    }

    fn snap(cred: Option<Vec<u8>>) -> Snapshot {
        let mut s = vec![None; TARGETS];
        s[ANTIGRAVITY_CREDENTIAL] = cred;
        s
    }

    #[test]
    fn go_keyring_macos_encoding_roundtrips_and_accepts_legacy_formats() {
        let payload = sample_cred("example@example.com", "example-access");
        let encoded = encode_go_keyring(&payload);
        assert!(encoded.starts_with("go-keyring-base64:"));
        assert_eq!(decode_go_keyring(&encoded).unwrap(), payload);
        let legacy = format!("go-keyring-encoded:{}", encode_hex(&payload));
        assert_eq!(decode_go_keyring(&legacy).unwrap(), payload);
        let plain = std::str::from_utf8(&payload).unwrap();
        assert_eq!(decode_go_keyring(plain).unwrap(), payload);
        assert!(decode_go_keyring("go-keyring-base64:!!").is_err());
    }

    #[test]
    fn hex_codec_roundtrip_and_rejects_invalid() {
        let payload = br#"{"token":{"access_token":"example"}}"#;
        let hex = encode_hex(payload);
        assert_eq!(decode_hex(&hex).as_deref(), Some(payload.as_slice()));
        assert_eq!(decode_hex(""), None);
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);
    }

    #[test]
    fn capture_binds_selected_refreshes_known_clears_logout_and_ignores_unknown() {
        let mut config = Antigravity {
            official_accounts: vec![
                Profile {
                    id: "aaaaaaaa".into(),
                    name: Some("账号一".into()),
                    ..Default::default()
                },
                Profile {
                    id: "bbbbbbbb".into(),
                    name: Some("账号二".into()),
                    account_id: Some("two@example.com".into()),
                    email: Some("two@example.com".into()),
                    official_auth: Some("stale".into()),
                    ..Default::default()
                },
            ],
            selected_official: "aaaaaaaa".into(),
            proxy_url: String::new(),
            extra: Default::default(),
        };
        // 首次登录绑定到已选中的未登录账号。
        let cred1 = sample_cred("One@Example.com", "example-secret-one");
        config = capture(config, &snap(Some(cred1.clone()))).unwrap();
        assert_eq!(config.selected_official, "aaaaaaaa");
        assert_eq!(
            config.official_accounts[0].account_id.as_deref(),
            Some("one@example.com")
        );
        assert_eq!(
            config.official_accounts[0].email.as_deref(),
            Some("One@Example.com")
        );
        assert_eq!(
            config.official_accounts[0].official_auth.as_deref(),
            Some(std::str::from_utf8(&cred1).unwrap())
        );

        // 切到已知账号二时，凭据刷新账号二并选中账号二。
        let cred2 = sample_cred("two@example.com", "example-secret-two");
        config = capture(config, &snap(Some(cred2.clone()))).unwrap();
        assert_eq!(config.selected_official, "bbbbbbbb");
        assert_eq!(
            config.official_accounts[1].official_auth.as_deref(),
            Some(std::str::from_utf8(&cred2).unwrap())
        );

        // 退出登录后清空当前账号快照，防止下次保存恢复旧令牌。
        config = capture(config, &snap(None)).unwrap();
        assert!(config.official_accounts[1].official_auth.is_none());
        assert!(config.official_accounts[0].official_auth.is_some());

        // 未知外部账号不自动入库。
        let unknown = sample_cred("unknown@example.com", "example-secret-three");
        let after = capture(config.clone(), &snap(Some(unknown))).unwrap();
        assert_eq!(after.official_accounts.len(), 2);
        assert_eq!(after.selected_official, "bbbbbbbb");
    }

    #[test]
    fn apply_adopts_unowned_login_into_new_account_instead_of_clearing_it() {
        let cred = sample_cred("one@example.com", "example-secret-one");
        let baseline = snap(Some(cred.clone()));
        let mut draft = Antigravity {
            official_accounts: vec![Profile {
                id: "aaaaaaaa".into(),
                name: Some("账号一".into()),
                ..Default::default()
            }],
            selected_official: "aaaaaaaa".into(),
            ..Default::default()
        };
        let mut after = baseline.clone();
        apply(&mut after, &baseline, &mut draft, &|| Ok(())).unwrap();
        assert_eq!(
            after[ANTIGRAVITY_CREDENTIAL].as_deref(),
            Some(cred.as_slice())
        );
        let p = &draft.official_accounts[0];
        assert_eq!(p.account_id.as_deref(), Some("one@example.com"));
        assert_eq!(
            p.official_auth.as_deref().map(str::as_bytes),
            Some(cred.as_slice())
        );

        // 已归属账号一后再新增账号二：账号一保留快照，活动凭据清空以待登录。
        draft.official_accounts.push(Profile {
            id: "bbbbbbbb".into(),
            name: Some("账号二".into()),
            ..Default::default()
        });
        draft.selected_official = "bbbbbbbb".into();
        let mut after = baseline.clone();
        apply(&mut after, &baseline, &mut draft, &|| Ok(())).unwrap();
        assert_eq!(after[ANTIGRAVITY_CREDENTIAL], None);
        assert!(draft.official_accounts[1].official_auth.is_none());
        assert!(draft.official_accounts[0].official_auth.is_some());
    }

    #[test]
    fn apply_marks_stored_legacy_credential_as_unified_and_updates_snapshot() {
        let mut legacy: Value =
            serde_json::from_slice(&sample_cred("one@example.com", "example-secret-one")).unwrap();
        legacy.as_object_mut().unwrap().remove("unified");
        let mut draft = Antigravity {
            official_accounts: vec![Profile {
                id: "aaaaaaaa".into(),
                name: Some("账号一".into()),
                account_id: Some("one@example.com".into()),
                official_auth: Some(legacy.to_string()),
                ..Default::default()
            }],
            selected_official: "aaaaaaaa".into(),
            ..Default::default()
        };
        let baseline = snap(None);
        let mut after = baseline.clone();
        apply(&mut after, &baseline, &mut draft, &|| Ok(())).unwrap();
        let written: Value =
            serde_json::from_slice(after[ANTIGRAVITY_CREDENTIAL].as_deref().unwrap()).unwrap();
        assert_eq!(written["unified"], Value::Bool(true));
        assert_eq!(written["token"], legacy["token"]);
        assert_eq!(
            draft.official_accounts[0]
                .official_auth
                .as_deref()
                .map(str::as_bytes),
            after[ANTIGRAVITY_CREDENTIAL].as_deref()
        );
        launch_check(&after, &draft).unwrap();
    }

    #[test]
    fn partial_or_malformed_credentials_fail_without_leaking_tokens() {
        let config = Antigravity::default();
        let partial = serde_json::to_vec(&json!({
            "token": {"access_token": "example-super-secret-value"}
        }))
        .unwrap();
        let err = capture(config.clone(), &snap(Some(partial)))
            .unwrap_err()
            .to_string();
        assert!(err.contains("不完整"), "{err}");
        assert!(!err.contains("example-super-secret-value"), "{err}");

        let bad_json = b"{not-json example-super-secret-value".to_vec();
        let err = capture(config, &snap(Some(bad_json)))
            .unwrap_err()
            .to_string();
        assert!(err.contains("格式无效"), "{err}");
        assert!(!err.contains("example-super-secret-value"), "{err}");
    }

    #[test]
    fn file_credential_backend_roundtrip_is_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let backend = FileCredentialBackend(dir.path().join("credential.json"));
        assert_eq!(backend.read().unwrap(), None);
        let cred = sample_cred("example@example.com", "example-access");
        backend.write(Some(&cred)).unwrap();
        assert_eq!(backend.read().unwrap().as_deref(), Some(cred.as_slice()));
        backend.write(None).unwrap();
        assert_eq!(backend.read().unwrap(), None);
    }
}
