//! Windows 注册表导出的 `.reg` 文件。读本机注册表时用系统自带的 `reg export` 导出成同样的格式再解析。
//!
//! 只关心字符串和 DWORD 两种值，DWORD 转成十进制文本；其他类型（含跨行的 hex 值）跳过。

use super::sessions;

/// 一个注册表项：完整路径和它下面的值。值名不区分大小写。
pub(super) struct RegKey {
    pub path: String,
    pub values: Vec<(String, String)>,
}

impl RegKey {
    pub fn get(&self, name: &str) -> &str {
        self.values
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map_or("", |(_, v)| v.as_str())
    }

    pub fn num(&self, name: &str) -> Option<i64> {
        self.get(name).trim().parse().ok()
    }

    /// 路径的上一级是 parent 时返回最后一级的名字，例如 `...\Sessions\web` 返回 `web`。
    pub fn child_of(&self, parent: &str) -> Option<&str> {
        let (dir, name) = self.path.rsplit_once('\\')?;
        let last = dir.rsplit('\\').next()?;
        (last.eq_ignore_ascii_case(parent) && !name.is_empty()).then_some(name)
    }
}

/// 不是 `.reg` 文件时返回 None。
pub(super) fn parse(text: &str) -> Option<Vec<RegKey>> {
    let mut lines = text.lines();
    let header = lines.next()?.trim_start_matches('\u{feff}').trim();
    if header != "Windows Registry Editor Version 5.00" && header != "REGEDIT4" {
        return None;
    }
    let mut out: Vec<RegKey> = Vec::new();
    let mut continued = false;
    for line in lines {
        let line = line.trim();
        if continued {
            continued = line.ends_with('\\');
            continue;
        }
        if let Some(path) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            out.push(RegKey {
                path: path.trim().to_string(),
                values: Vec::new(),
            });
            continue;
        }
        let value = line
            .strip_prefix('"')
            .and_then(quoted)
            .and_then(|(name, rest)| Some((name, rest.trim_start().strip_prefix('=')?.trim())));
        let Some((name, raw)) = value else {
            continued = line.ends_with('\\');
            continue;
        };
        let value = if let Some(s) = raw.strip_prefix('"') {
            quoted(s).map(|(v, _)| v)
        } else if let Some(hex) = raw.strip_prefix("dword:") {
            u32::from_str_radix(hex.trim(), 16)
                .ok()
                .map(|n| n.to_string())
        } else {
            continued = raw.ends_with('\\');
            None
        };
        if let (Some(v), Some(key)) = (value, out.last_mut()) {
            key.values.push((name, v));
        }
    }
    Some(out)
}

/// 开头的引号已经去掉，读到配对的引号为止，处理 `\\` 和 `\"`；返回内容和引号后面的部分。
fn quoted(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?.1),
            '"' => return Some((out, &s[i + 1..])),
            _ => out.push(c),
        }
    }
    None
}

/// 解开 `%XX` 转义（PuTTY、WinSCP 的会话名和 WinSCP.ini 的值）；解出的字节不是 UTF-8 时按 GBK 读。
pub(super) fn unmunge(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    sessions::decode(&out)
}

/// 导出本机注册表的一个项（含子项）；项不存在或导出失败时返回 None。key 形如 `HKCU\Software\...`。
#[cfg(windows)]
pub(super) fn export(key: &str) -> Option<Vec<RegKey>> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let file = std::env::temp_dir().join(format!("rain-term-{}.reg", crate::util::new_id()));
    let ok = Command::new("reg")
        .args(["export", key])
        .arg(&file)
        .arg("/y")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status()
        .is_ok_and(|s| s.success());
    let text = ok.then(|| sessions::read_text(&file)).flatten();
    let _ = std::fs::remove_file(&file);
    parse(&text?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strings_dwords_and_skips_hex() {
        let text = "\u{feff}Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\My%20Server]\r\n\
\"HostName\"=\"root@10.0.0.1\"\r\n\
\"PortNumber\"=dword:00000016\r\n\
\"Colour0\"=hex:01,02,\\\r\n  03,04\r\n\
\"PublicKeyFile\"=\"C:\\\\keys\\\\a \\\"b\\\".ppk\"\r\n\
@=\"default\"\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\db]\r\n\
\"hostname\"=\"10.0.0.2\"\r\n";
        let keys = parse(text).unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].child_of("Sessions"), Some("My%20Server"));
        assert_eq!(keys[0].get("hostname"), "root@10.0.0.1");
        assert_eq!(keys[0].num("PortNumber"), Some(22));
        assert_eq!(keys[0].get("PublicKeyFile"), r#"C:\keys\a "b".ppk"#);
        assert_eq!(keys[0].values.len(), 3, "hex 值和默认值跳过");
        assert_eq!(keys[1].get("HostName"), "10.0.0.2");
        assert!(parse("[Sessions\\a]\nHostName=x\n").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn exports_local_registry() {
        let keys = export(r"HKCU\Environment").unwrap();
        assert!(keys[0].path.ends_with(r"\Environment"), "{}", keys[0].path);
        assert!(export(r"HKCU\Software\rain-term-missing-key").is_none());
    }

    #[test]
    fn unmunges_percent_escapes() {
        assert_eq!(unmunge("My%20Server%2A"), "My Server*");
        assert_eq!(unmunge("%E7%94%9F%E4%BA%A7/db"), "生产/db");
        assert_eq!(unmunge("%C9%FA%B2%FA"), "生产", "PuTTY 按系统代码页转义");
        assert_eq!(unmunge("100%"), "100%");
    }
}
