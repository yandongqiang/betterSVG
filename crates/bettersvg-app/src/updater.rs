//! 轻量「检查更新」模块：查询 GitHub Releases API，并在 Windows 上用系统默认浏览器打开链接。

use std::cmp::Ordering;

pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/yandongqiang/betterSVG/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://github.com/yandongqiang/betterSVG/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate {
        current: String,
    },
    Available {
        current: String,
        latest: String,
        url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
    })
}

pub fn compare_versions(
    current: &str,
    latest_tag: &str,
    html_url: &str,
) -> Result<UpdateCheckResult, String> {
    let cur = parse_semver(current).ok_or_else(|| format!("无法解析当前版本号：{current}"))?;
    let lat =
        parse_semver(latest_tag).ok_or_else(|| format!("无法解析最新版本号：{latest_tag}"))?;
    if lat > cur {
        Ok(UpdateCheckResult::Available {
            current: current.trim().to_string(),
            latest: latest_tag.trim().to_string(),
            url: if html_url.trim().is_empty() {
                RELEASES_PAGE_URL.to_string()
            } else {
                html_url.trim().to_string()
            },
        })
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current: current.trim().to_string(),
        })
    }
}

/// 校验仅允许 http:// 或 https:// 开头的链接，拒绝其它协议、空白与控制字符，
/// 避免把任意协议或命令行参数交给系统外壳。
pub fn validate_http_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("链接为空".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("链接包含空白或控制字符".into());
    }
    let rest = url
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &url[7..])
        .or_else(|| {
            url.get(..8)
                .filter(|s| s.eq_ignore_ascii_case("https://"))
                .map(|_| &url[8..])
        });
    match rest {
        Some(host) if !host.is_empty() && !host.starts_with('/') => Ok(()),
        Some(_) => Err("链接缺少主机名".into()),
        None => Err("仅支持打开 http/https 链接".into()),
    }
}

/// 用系统默认浏览器打开 http/https 链接。
pub fn open_url(url: &str) -> Result<(), String> {
    validate_http_url(url)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        let verb = wide("open");
        let target = wide(url);
        // SAFETY: verb/target 都是空终止的 UTF-16 缓冲区；其余指针按 ShellExecuteW
        // 约定传 NULL；调用仅启动系统默认浏览器，不涉及借用或所有权。
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = result as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(format!("系统未能启动默认浏览器（错误码 {code}）"))
        }
    }
    #[cfg(not(windows))]
    {
        Err("当前平台暂不支持打开浏览器，请手动访问链接".into())
    }
}

pub fn check_for_updates() -> Result<UpdateCheckResult, String> {
    let current = env!("CARGO_PKG_VERSION");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = format!(
            "$r = Invoke-RestMethod -Uri '{LATEST_RELEASE_API}' -TimeoutSec 8 -Headers @{{ 'User-Agent' = 'betterSVG/{current}' }}; \
             Write-Output ($r.tag_name + '|' + $r.html_url)"
        );
        let output = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("无法启动更新检查：{e}"))?;
        if !output.status.success() {
            return Err("检查更新失败（网络不可用或 GitHub API 限流）".into());
        }
        let line = String::from_utf8_lossy(&output.stdout);
        let line = line.trim();
        let (tag, url) = line
            .split_once('|')
            .ok_or_else(|| "GitHub Releases 响应格式异常".to_string())?;
        compare_versions(current, tag, url)
    }
    #[cfg(not(windows))]
    {
        let _ = current;
        Err("当前平台暂不支持自动检查更新，请访问 GitHub Releases 页面".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compare_handles_prefix_and_prerelease() {
        assert!(matches!(
            compare_versions("0.1.0", "v0.1.0", ""),
            Ok(UpdateCheckResult::UpToDate { .. })
        ));
        assert!(matches!(
            compare_versions("0.1.0", "v0.2.0", "https://example.com"),
            Ok(UpdateCheckResult::Available { latest, url, .. })
                if latest == "v0.2.0" && url == "https://example.com"
        ));
        assert!(matches!(
            compare_versions("0.2.0", "v0.1.9-rc1", ""),
            Ok(UpdateCheckResult::UpToDate { .. })
        ));
        assert!(parse_semver("invalid").is_none());
        assert!(parse_semver("1.2").is_none());
        assert!(parse_semver("1.2.3.4").is_none());
    }

    #[test]
    fn validate_http_url_accepts_only_http_and_https() {
        assert!(
            validate_http_url("https://github.com/yandongqiang/betterSVG/releases/latest").is_ok()
        );
        assert!(validate_http_url("http://example.com/path?x=1#frag").is_ok());
        assert!(validate_http_url("HTTPS://Example.com/Release").is_ok());

        for bad in [
            "",
            "file:///C:/Windows/System32/calc.exe",
            "cmd:calc",
            "cmd://calc",
            "powershell:Start-Process calc",
            "javascript:alert(1)",
            "ftp://example.com/file",
            "mailto:someone@example.com",
            "https://",
            "http://",
            "https:///path",
            " http://example.com",
            "http://example.com ",
            "http://example.com/a b",
            "https://exa\nmple.com",
            "https://example.com/\r\ncalc",
        ] {
            assert!(validate_http_url(bad).is_err(), "应拒绝非法链接：{bad:?}");
        }
    }

    #[test]
    fn open_url_rejects_non_http_without_launching_browser() {
        assert!(open_url("").is_err());
        assert!(open_url("file:///C:/Windows/System32/calc.exe").is_err());
        assert!(open_url("cmd://calc").is_err());
    }
}
