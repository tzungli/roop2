//! Shared folders on a NAS or a Windows computer: listing them and signing in to one.
//!
//! On Windows this calls the network API directly. `net use` would need the password as an
//! argument, where other programs on the computer can read it.

use serde::Serialize;
use std::time::Duration;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_BAD_NETPATH: u32 = 53;
const ERROR_NETWORK_ACCESS_DENIED: u32 = 65;
const ERROR_BAD_NET_NAME: u32 = 67;
const ERROR_INVALID_PASSWORD: u32 = 86;
const ERROR_SESSION_CREDENTIAL_CONFLICT: u32 = 1219;
const ERROR_SMB_GUEST_LOGON_BLOCKED: u32 = 1272;
const ERROR_LOGON_FAILURE: u32 = 1326;
const ERROR_ACCOUNT_RESTRICTION: u32 = 1327;
const ERROR_ACCOUNT_DISABLED: u32 = 1331;
const ERROR_BAD_USERNAME: u32 = 2202;

const WHERE_TO_FIND_THE_NAME: &str =
    "請在 NAS 的管理網頁查看名稱（Synology：控制台的「共用資料夾」；QNAP：控制台的「權限」→「共用資料夾」），再填入「共用資料夾名稱」。";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SmbShare {
    pub name: String,
    pub comment: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SmbTarget {
    pub host: String,
    pub share: String,
    /// Backslash separated, without leading or trailing separators
    pub sub_path: String,
}

impl SmbTarget {
    /// Accepts what people paste: `\\nas\music`, `smb://nas/music`, or a share with a subfolder.
    pub fn parse(host: &str, share: &str, sub_path: &str) -> Self {
        fn parts(text: &str) -> Vec<&str> {
            text.split(['\\', '/']).map(str::trim).filter(|p| !p.is_empty()).collect()
        }
        let host = host.trim();
        let host = match host.get(..4) {
            Some(scheme) if scheme.eq_ignore_ascii_case("smb:") => &host[4..],
            _ => host,
        };
        let host_parts = parts(host);
        let mut folders = parts(share);
        if folders.is_empty() {
            folders = host_parts.iter().skip(1).copied().collect();
        }
        folders.extend(parts(sub_path));
        Self {
            host: host_parts.first().unwrap_or(&"").to_string(),
            share: folders.first().unwrap_or(&"").to_string(),
            sub_path: folders.get(1..).unwrap_or_default().join("\\"),
        }
    }
}

fn is_sign_in_error(code: u32) -> bool {
    matches!(
        code,
        ERROR_ACCESS_DENIED
            | ERROR_NETWORK_ACCESS_DENIED
            | ERROR_INVALID_PASSWORD
            | ERROR_SMB_GUEST_LOGON_BLOCKED
            | ERROR_LOGON_FAILURE
            | ERROR_ACCOUNT_RESTRICTION
            | ERROR_ACCOUNT_DISABLED
            | ERROR_BAD_USERNAME
    )
}

/// The message for an error that means the same when listing folders and when opening one
fn common_error_message(code: u32, host: &str) -> String {
    match code {
        ERROR_BAD_NETPATH => unreachable_message(host),
        ERROR_SESSION_CREDENTIAL_CONFLICT => {
            "Windows 已經用另一個帳號連線到這台伺服器，不能同時使用兩個帳號。請改填原本的帳號，或登出 Windows 後再試一次。".to_string()
        }
        ERROR_ACCOUNT_RESTRICTION | ERROR_ACCOUNT_DISABLED => {
            "伺服器不允許這個帳號登入。帳號可能已停用，或沒有設定密碼。".to_string()
        }
        _ => format!("無法連線到伺服器 {}（錯誤代碼 {}）。", host, code),
    }
}

fn unreachable_message(host: &str) -> String {
    format!("無法連線到 {}。請確認 NAS 已開機、和這台電腦在同一個網路，並且已啟用 SMB 檔案服務。", host)
}

fn list_error_message(code: u32, host: &str, has_account: bool) -> String {
    match code {
        c if is_sign_in_error(c) && !has_account => {
            "這台伺服器要登入後才會列出共用資料夾。請填入 NAS 的帳號與密碼，再按一次「列出共用資料夾」。".to_string()
        }
        ERROR_ACCESS_DENIED | ERROR_NETWORK_ACCESS_DENIED => {
            format!("這台伺服器不允許列出共用資料夾。{}", WHERE_TO_FIND_THE_NAME)
        }
        ERROR_LOGON_FAILURE | ERROR_INVALID_PASSWORD | ERROR_BAD_USERNAME => "帳號或密碼不正確。".to_string(),
        _ => common_error_message(code, host),
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn open_error_message(code: u32, target: &SmbTarget, has_account: bool) -> String {
    match code {
        c if is_sign_in_error(c) && !has_account => {
            format!("共用資料夾「{}」需要登入。請填入 NAS 的帳號與密碼。", target.share)
        }
        ERROR_ACCESS_DENIED | ERROR_NETWORK_ACCESS_DENIED => {
            format!("這個帳號沒有讀取共用資料夾「{}」的權限。", target.share)
        }
        ERROR_LOGON_FAILURE | ERROR_INVALID_PASSWORD | ERROR_BAD_USERNAME => "帳號或密碼不正確。".to_string(),
        ERROR_BAD_NET_NAME => {
            format!("伺服器上找不到共用資料夾「{}」。可以清空「共用資料夾名稱」，再從清單中選擇。", target.share)
        }
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => format!("找不到子目錄「{}」。", target.sub_path),
        _ => common_error_message(code, &target.host),
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Foundation::{ERROR_MORE_DATA, NO_ERROR};
    use windows::Win32::NetworkManagement::NetManagement::NetApiBufferFree;
    use windows::Win32::NetworkManagement::WNet::{
        WNetAddConnection2W, WNetCancelConnection2W, CONNECT_TEMPORARY, NETRESOURCEW, NET_CONNECT_FLAGS,
        RESOURCETYPE_ANY,
    };
    use windows::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1};

    /// Signs in for this Windows session only; nothing is remembered.
    fn add_connection(unc: &str, username: &str, password: &str) -> Result<(), u32> {
        let mut remote: Vec<u16> = unc.encode_utf16().chain([0]).collect();
        let resource = NETRESOURCEW {
            dwType: RESOURCETYPE_ANY,
            lpRemoteName: PWSTR(remote.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: every string is null-terminated and outlives the call
        let code = unsafe {
            WNetAddConnection2W(&resource, &HSTRING::from(password), &HSTRING::from(username), CONNECT_TEMPORARY)
        };
        if code == NO_ERROR { Ok(()) } else { Err(code.0) }
    }

    fn cancel_connection(unc: &str, force: bool) {
        // SAFETY: the string is null-terminated and outlives the call
        let _ = unsafe { WNetCancelConnection2W(&HSTRING::from(unc), NET_CONNECT_FLAGS(0), force) };
    }

    /// Folders only: no printers, no IPC$, no hidden or administrative shares
    pub(super) fn is_ordinary_folder(name: &str, share_type: u32) -> bool {
        const TYPE_MASK: u32 = 0xFF;
        const STYPE_SPECIAL: u32 = 0x8000_0000;
        share_type & TYPE_MASK == 0 && share_type & STYPE_SPECIAL == 0 && !name.is_empty() && !name.ends_with('$')
    }

    pub fn enumerate(host: &str) -> Result<Vec<SmbShare>, u32> {
        let server = HSTRING::from(format!("\\\\{}", host));
        let mut shares = Vec::new();
        let mut resume = 0u32;
        loop {
            let mut buffer: *mut u8 = std::ptr::null_mut();
            let (mut read, mut total) = (0u32, 0u32);
            // SAFETY: Windows allocates `buffer` with `read` SHARE_INFO_1 entries whose strings
            // point into the same buffer. They are copied before the buffer is freed.
            let code = unsafe {
                let code =
                    NetShareEnum(&server, 1, &mut buffer, u32::MAX, &mut read, &mut total, Some(&mut resume));
                if !buffer.is_null() {
                    if code == NO_ERROR.0 || code == ERROR_MORE_DATA.0 {
                        for info in std::slice::from_raw_parts(buffer as *const SHARE_INFO_1, read as usize) {
                            let text = |s: PWSTR| if s.is_null() { String::new() } else { String::from_utf16_lossy(s.as_wide()) };
                            let name = text(info.shi1_netname);
                            if is_ordinary_folder(&name, info.shi1_type.0) {
                                shares.push(SmbShare { name, comment: text(info.shi1_remark).trim().to_string() });
                            }
                        }
                    }
                    NetApiBufferFree(Some(buffer as *const _));
                }
                code
            };
            if code == ERROR_MORE_DATA.0 && read > 0 {
                continue;
            }
            if code != NO_ERROR.0 {
                return Err(code);
            }
            shares.sort_by_key(|s| s.name.to_lowercase());
            return Ok(shares);
        }
    }

    pub fn list(host: &str, username: &str, password: &str) -> Result<Vec<SmbShare>, u32> {
        if username.is_empty() {
            return enumerate(host);
        }
        let ipc = format!("\\\\{}\\IPC$", host);
        match add_connection(&ipc, username, password) {
            Ok(()) => {
                let result = enumerate(host);
                // Otherwise a second attempt with another account would be refused
                cancel_connection(&ipc, false);
                result
            }
            // Windows is already signed in to this server, so ask with that account
            Err(ERROR_SESSION_CREDENTIAL_CONFLICT) => {
                enumerate(host).map_err(|_| ERROR_SESSION_CREDENTIAL_CONFLICT)
            }
            Err(code) => Err(code),
        }
    }

    pub fn open(unc_base: &str, unc_full: &str, username: &str, password: &str) -> Result<(), u32> {
        let readable = || {
            std::fs::read_dir(unc_full).map(|_| ()).map_err(|e| e.raw_os_error().unwrap_or_default() as u32)
        };
        if username.is_empty() {
            return readable();
        }
        match add_connection(unc_base, username, password) {
            Ok(()) => {}
            Err(ERROR_SESSION_CREDENTIAL_CONFLICT) => {
                // Keep an existing connection that works; music may be playing from it
                if readable().is_ok() {
                    return Ok(());
                }
                cancel_connection(unc_base, true);
                add_connection(unc_base, username, password)?;
            }
            Err(code) => return Err(code),
        }
        readable()
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_smbutil_view(text: &str) -> Vec<SmbShare> {
    text.lines()
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let type_pos = tokens.iter().position(|t| t.eq_ignore_ascii_case("Disk")).filter(|&p| p >= 1)?;
            let name = tokens[..type_pos].join(" ");
            (!name.ends_with('$')).then(|| SmbShare { name, comment: tokens[type_pos + 1..].join(" ") })
        })
        .collect()
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use super::*;

    #[cfg(target_os = "macos")]
    pub fn enumerate(host: &str) -> Result<Vec<SmbShare>, u32> {
        let output = std::process::Command::new("smbutil")
            .args(["view", "-N", &format!("//{}", host)])
            .output()
            .map_err(|_| ERROR_ACCESS_DENIED)?;
        if !output.status.success() {
            return Err(ERROR_ACCESS_DENIED);
        }
        Ok(parse_smbutil_view(&String::from_utf8_lossy(&output.stdout)))
    }

    #[cfg(not(target_os = "macos"))]
    pub fn enumerate(_host: &str) -> Result<Vec<SmbShare>, u32> {
        Err(ERROR_ACCESS_DENIED)
    }

    /// `smbutil` takes a password only as an argument, so the list is requested as a guest
    pub fn list(host: &str, _username: &str, _password: &str) -> Result<Vec<SmbShare>, u32> {
        enumerate(host)
    }
}

pub use platform::enumerate;
#[cfg(target_os = "windows")]
pub use platform::open;

/// Opens the share, signing in first when an account is given.
#[cfg(target_os = "windows")]
pub fn open_share(target: &SmbTarget, unc_base: &str, unc_full: &str, username: &str, password: &str) -> Result<(), String> {
    open(unc_base, unc_full, username, password)
        .map_err(|code| open_error_message(code, target, !username.is_empty()))
}

/// Finds out within seconds whether the server answers. The Windows calls can take much longer.
async fn check_reachable(host: &str) -> Result<(), String> {
    let lookup = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, 445))).await;
    let addresses: Vec<_> = match lookup {
        Ok(Ok(found)) => found.collect(),
        _ => return Err(format!("找不到名稱為「{}」的伺服器，請改填 IP 位址。", host)),
    };
    for address in addresses {
        let attempt = tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect(address)).await;
        if matches!(attempt, Ok(Ok(_))) {
            return Ok(());
        }
    }
    Err(unreachable_message(host))
}

async fn list_shares(host: String, username: String, password: String) -> Result<Vec<SmbShare>, String> {
    crate::app_log::hide(&password);
    check_reachable(&host).await?;
    let has_account = !username.is_empty();
    let server = host.clone();
    let listing = tokio::task::spawn_blocking(move || platform::list(&server, &username, &password));
    let result = tokio::time::timeout(Duration::from_secs(20), listing)
        .await
        .map_err(|_| unreachable_message(&host))?
        .map_err(|e| e.to_string())?;
    match result {
        Ok(shares) if shares.is_empty() && !has_account => {
            Err("這台伺服器沒有列出任何共用資料夾。請填入 NAS 的帳號與密碼，再按一次「列出共用資料夾」。".to_string())
        }
        Ok(shares) if shares.is_empty() => {
            Err(format!("這台伺服器沒有列出任何共用資料夾。{}", WHERE_TO_FIND_THE_NAME))
        }
        Ok(shares) => Ok(shares),
        Err(_) if cfg!(not(target_os = "windows")) => {
            Err("無法列出這台伺服器的共用資料夾。請先在 Finder「前往 ➔ 連接伺服器 (Cmd+K)」連線，再填入「共用資料夾名稱」。".to_string())
        }
        Err(code) => Err(list_error_message(code, &host, has_account)),
    }
}

#[tauri::command]
pub async fn samba_list_shares(host: String, username: String, password: String) -> Result<serde_json::Value, String> {
    let host = SmbTarget::parse(&host, "", "").host;
    if host.is_empty() {
        return Ok(serde_json::json!({ "success": false, "error": "請輸入伺服器 IP 或主機名稱" }));
    }
    Ok(match list_shares(host, username.trim().to_string(), password).await {
        Ok(shares) => serde_json::json!({ "success": true, "shares": shares }),
        Err(error) => serde_json::json!({ "success": false, "error": error }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(host: &str, share: &str, sub_path: &str) -> SmbTarget {
        SmbTarget { host: host.into(), share: share.into(), sub_path: sub_path.into() }
    }

    #[test]
    fn separate_fields_are_read_as_before() {
        assert_eq!(SmbTarget::parse(" 192.168.1.100 ", "music", "FLAC/Hi-Res"), target("192.168.1.100", "music", "FLAC\\Hi-Res"));
        assert_eq!(SmbTarget::parse("\\\\NAS", "\\My Music\\", ""), target("NAS", "My Music", ""));
    }

    #[test]
    fn pasted_addresses_are_split() {
        assert_eq!(SmbTarget::parse("\\\\NAS\\music\\FLAC", "", ""), target("NAS", "music", "FLAC"));
        assert_eq!(SmbTarget::parse("smb://nas.local/音樂/", "", "古典"), target("nas.local", "音樂", "古典"));
        assert_eq!(SmbTarget::parse("nas", "music/FLAC", "2024"), target("nas", "music", "FLAC\\2024"));
        assert_eq!(SmbTarget::parse("smb://nas", "", ""), target("nas", "", ""));
        assert_eq!(SmbTarget::parse("伺服器", "", ""), target("伺服器", "", ""));
        assert_eq!(SmbTarget::parse("", "", ""), SmbTarget::default());
    }

    #[test]
    fn a_refused_listing_says_what_to_do_next() {
        for code in [ERROR_ACCESS_DENIED, ERROR_LOGON_FAILURE, ERROR_SMB_GUEST_LOGON_BLOCKED] {
            assert!(list_error_message(code, "nas", false).contains("帳號與密碼"));
        }
        assert!(list_error_message(ERROR_LOGON_FAILURE, "nas", true).contains("不正確"));
        assert!(list_error_message(ERROR_ACCESS_DENIED, "nas", true).contains("管理網頁"));
        assert!(list_error_message(ERROR_BAD_NETPATH, "nas", true).contains("已開機"));
    }

    #[test]
    fn a_wrong_folder_name_points_back_to_the_list() {
        let t = target("nas", "musik", "");
        assert!(open_error_message(ERROR_BAD_NET_NAME, &t, true).contains("從清單中選擇"));
        assert!(open_error_message(ERROR_ACCESS_DENIED, &t, false).contains("需要登入"));
    }

    #[test]
    fn smbutil_output_is_read() {
        let text = "Share                                           Type    Comments\n-------------------------------\nMy Music                                        Disk    All albums\nIPC$                                            Pipe    IPC Service\nC$                                              Disk    \n\n3 shares listed\n";
        assert_eq!(parse_smbutil_view(text), vec![SmbShare { name: "My Music".into(), comment: "All albums".into() }]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn system_shares_and_printers_are_left_out() {
        use super::platform::is_ordinary_folder;
        assert!(is_ordinary_folder("music", 0));
        assert!(!is_ordinary_folder("HP LaserJet", 1));
        assert!(!is_ordinary_folder("IPC$", 0x8000_0003));
        assert!(!is_ordinary_folder("ADMIN$", 0x8000_0000));
        assert!(!is_ordinary_folder("private$", 0));
    }

    /// Reads the share list of this computer through the real Windows call
    #[cfg(target_os = "windows")]
    #[test]
    fn this_computer_can_be_listed() {
        match enumerate("localhost") {
            Ok(shares) => assert!(shares.iter().all(|s| !s.name.ends_with('$'))),
            Err(code) => eprintln!("file sharing is not available here (error {})", code),
        }
    }
}
