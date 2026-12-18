//! 轻量「检查更新」模块：查询 GitHub Releases API，零新增 Cargo 依赖。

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
}
