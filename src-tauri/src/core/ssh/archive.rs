//! 在服务器上用 tar、zip 等命令压缩和解压：数据不经过本机，大目录也只要执行一条命令。

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Output, SshClient, SshError};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// 检查脚本先输出这个标记，之前的内容（如 .bashrc 打印的）丢弃。
const MARKER: &str = "#rt-archive";
/// 输出文件已经存在时脚本的退出码。
const EXISTS: u32 = 97;
const STDERR_LIMIT: usize = 16 * 1024;
/// 这些是 tar 在真正的错误之后补充的总结，报错时跳过。
const NOISE: [&str; 3] = [
    "Exiting with failure status",
    "Child returned status",
    "Error is not recoverable",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Zip,
    Gz,
    Bz2,
    Xz,
    Zst,
}

use Format::*;

/// 能压缩成的格式，按界面上的顺序。
pub const COMPRESS_FORMATS: [Format; 6] = [TarGz, Zip, TarXz, TarZst, TarBz2, Tar];
const ALL: [Format; 10] = [Tar, TarGz, TarBz2, TarXz, TarZst, Zip, Gz, Bz2, Xz, Zst];

/// 按后缀识别压缩包，长的在前。
const SUFFIXES: [(&str, Format); 15] = [
    (".tar.gz", TarGz),
    (".tgz", TarGz),
    (".tar.bz2", TarBz2),
    (".tbz2", TarBz2),
    (".tbz", TarBz2),
    (".tar.xz", TarXz),
    (".txz", TarXz),
    (".tar.zst", TarZst),
    (".tzst", TarZst),
    (".tar", Tar),
    (".zip", Zip),
    (".gz", Gz),
    (".bz2", Bz2),
    (".xz", Xz),
    (".zst", Zst),
];

impl Format {
    /// 压缩时加在文件名后面的扩展名，不带点。
    pub fn ext(self) -> &'static str {
        match self {
            Tar => "tar",
            TarGz => "tar.gz",
            TarBz2 => "tar.bz2",
            TarXz => "tar.xz",
            TarZst => "tar.zst",
            Zip => "zip",
            Gz => "gz",
            Bz2 => "bz2",
            Xz => "xz",
            Zst => "zst",
        }
    }

    /// 按文件名识别压缩包，返回格式和去掉后缀后的名字；只有后缀的名字（如 .gz）不算。
    pub fn detect(name: &str) -> Option<(Format, &str)> {
        let lower = name.to_ascii_lowercase();
        SUFFIXES
            .iter()
            .find(|(s, _)| lower.len() > s.len() && lower.ends_with(s))
            .map(|(s, f)| (*f, &name[..name.len() - s.len()]))
    }

    /// 只压缩单个文件的格式，解压出的是一个文件。
    pub fn single(self) -> bool {
        matches!(self, Gz | Bz2 | Xz | Zst)
    }

    /// 压缩或解压时服务器上要有的命令。
    fn needs(self, extract: bool) -> &'static [&'static str] {
        match self {
            Tar => &["tar"],
            TarGz => &["tar", "gzip"],
            TarBz2 => &["tar", "bzip2"],
            TarXz => &["tar", "xz"],
            TarZst => &["tar", "zstd"],
            Zip if extract => &["unzip"],
            Zip => &["zip"],
            Gz => &["gzip"],
            Bz2 => &["bzip2"],
            Xz => &["xz"],
            Zst => &["zstd"],
        }
    }

    /// tar 选择压缩方式的参数；zstd 用 -I，只有 GNU tar 支持。
    fn tar_flag(self) -> &'static str {
        match self {
            TarGz => "-z ",
            TarBz2 => "-j ",
            TarXz => "-J ",
            TarZst => "-I zstd ",
            _ => "",
        }
    }
}

/// 服务器上能用的格式，以及不能用的格式缺少哪些命令、能不能用包管理器安装。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tools {
    pub compress: Vec<Format>,
    pub extract: Vec<Format>,
    /// 压缩成这些格式时缺少的命令；tar 不是 GNU tar 时 tar.zst 缺的是 tar。
    pub compress_missing: BTreeMap<Format, Vec<&'static str>>,
    pub extract_missing: BTreeMap<Format, Vec<&'static str>>,
    /// 服务器上的包管理器，如 apt-get；找不到时为 None。
    pub installer: Option<String>,
    /// 登录用户是 root，安装时不用 sudo。
    pub root: bool,
}

impl Tools {
    pub fn can(&self, format: Format, extract: bool) -> bool {
        if extract {
            self.extract.contains(&format)
        } else {
            self.compress.contains(&format)
        }
    }
}

/// 要在服务器上执行的压缩或解压。路径都是绝对路径。
#[derive(Debug, Clone)]
pub enum Job {
    /// 把 dir 下的 names 打包成 dest 目录下的 file；dest 不存在时创建，file 已存在时不覆盖。
    Compress {
        dir: String,
        names: Vec<String>,
        format: Format,
        dest: String,
        file: String,
    },
    /// 把 archive 解压到 dest，同名文件覆盖；单文件格式解压成 dest 下的 file。
    Extract {
        archive: String,
        format: Format,
        dest: String,
        file: String,
    },
}

#[derive(Debug)]
pub enum ArchiveError {
    /// 压缩的输出文件已经存在。
    Exists,
    /// 命令执行失败，附上它报的错。
    Failed(String),
    Ssh(SshError),
}

impl From<SshError> for ArchiveError {
    fn from(e: SshError) -> Self {
        ArchiveError::Ssh(e)
    }
}

/// 用单引号包起来，sh、bash、zsh、fish 都按原样传给命令。
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn probe_script() -> String {
    format!(
        "printf '%s\\n' '{MARKER}'\n\
         for c in tar gzip bzip2 xz zstd zip unzip; do command -v \"$c\" >/dev/null 2>&1 && echo \"$c\"; done\n\
         for m in {}; do command -v \"$m\" >/dev/null 2>&1 && {{ echo \"pkg:$m\"; break; }}; done\n\
         echo \"uid:$(id -u)\"\n\
         tar --version 2>/dev/null | head -n 1\n",
        INSTALLERS.join(" ")
    )
}

/// 认识的包管理器，前面的优先：同时有 dnf 和 yum 时用 dnf。
const INSTALLERS: [&str; 6] = ["apt-get", "dnf", "yum", "apk", "zypper", "pacman"];

fn parse_tools(out: &str) -> Tools {
    let Some((_, body)) = out.split_once(MARKER) else {
        return Tools::default();
    };
    let lines: Vec<&str> = body.lines().map(str::trim).collect();
    let found: HashSet<&str> = lines.iter().copied().collect();
    let gnu = body.contains("GNU tar");
    let missing = |f: Format, extract: bool| {
        let mut m: Vec<&'static str> = f
            .needs(extract)
            .iter()
            .copied()
            .filter(|c| !found.contains(c))
            .collect();
        if f == TarZst && !gnu && !m.contains(&"tar") {
            m.insert(0, "tar");
        }
        m
    };
    let split = |formats: &[Format], extract: bool| {
        let mut ok = Vec::new();
        let mut lack = BTreeMap::new();
        for &f in formats {
            let m = missing(f, extract);
            if m.is_empty() {
                ok.push(f);
            } else {
                lack.insert(f, m);
            }
        }
        (ok, lack)
    };
    let (compress, compress_missing) = split(&COMPRESS_FORMATS, false);
    let (extract, extract_missing) = split(&ALL, true);
    Tools {
        compress,
        extract,
        compress_missing,
        extract_missing,
        installer: lines
            .iter()
            .filter_map(|l| l.strip_prefix("pkg:"))
            .find(|m| INSTALLERS.contains(m))
            .map(str::to_string),
        root: lines.contains(&"uid:0"),
    }
}

/// 生成执行 job 的 sh 脚本。命令在后台执行，前台读标准输入：SSH channel 关闭（取消）时
/// 标准输入结束，结束命令。压缩失败或被取消时删掉没写完的压缩包。
/// settle 在命令结束后执行，可以修改退出码 $s；最后 $s 不为 0 时执行 cleanup。
fn script(job: &Job) -> String {
    let (prepare, command, settle, cleanup) = match job {
        Job::Compress {
            dir,
            names,
            format,
            dest,
            file,
        } => {
            let out = quote(&join(dest, file));
            // 以 - 开头的名字会被 zip 当成参数。
            let names: Vec<String> = names
                .iter()
                .map(|n| {
                    quote(&if n.starts_with('-') {
                        format!("./{n}")
                    } else {
                        n.clone()
                    })
                })
                .collect();
            let names = names.join(" ");
            let command = match format {
                Zip => format!("zip -r -q -y {out} {names}"),
                f => format!("tar {}-cf {out} -- {names}", f.tar_flag()),
            };
            let prepare = format!(
                "mkdir -p -- {} || exit 1\n{{ [ -e {out} ] || [ -L {out} ]; }} && exit {EXISTS}\ncd -- {} || exit 1\n",
                quote(dest),
                quote(dir)
            );
            // GNU tar 退出码 1 只表示有文件在打包时变了（如正在写的日志），压缩包是完整的；
            // 压缩程序出错时是 2。其他 tar 的 1 是真的失败。
            let settle = match format {
                Zip => "",
                _ => {
                    "[ $s -eq 1 ] && case $(tar --version 2>/dev/null) in *'GNU tar'*) s=0 ;; esac\n"
                }
            };
            (
                prepare,
                command,
                settle.to_string(),
                format!("rm -f -- {out}"),
            )
        }
        Job::Extract {
            archive,
            format,
            dest,
            file,
        } => {
            let a = quote(archive);
            let prepare = format!(
                "mkdir -p -- {d} || exit 1\ncd -- {d} || exit 1\n",
                d = quote(dest)
            );
            match format {
                Zip => (
                    prepare,
                    format!("unzip -o -q {a}"),
                    String::new(),
                    ":".to_string(),
                ),
                // 先解压到同目录的临时文件，成功后再换上去：失败或取消时已有的同名文件不受影响。
                // set -C 让 > 只新建文件，不会写进别人事先放好的链接。
                f if f.single() => {
                    let out = quote(file);
                    let tool = f.needs(true)[0];
                    (
                        format!(
                            "{prepare}[ -d {out} ] && {{ printf '%s: Is a directory\\n' {out} >&2; exit 1; }}\n\
                             t=.rain-term.$$.tmp\nset -C\n"
                        ),
                        format!("{tool} -dc -- {a} > \"$t\""),
                        format!("[ $s -eq 0 ] && {{ mv -f -- \"$t\" {out} || s=$?; }}\n"),
                        "rm -f -- \"$t\"".to_string(),
                    )
                }
                f => (
                    prepare,
                    format!("tar {}-xf {a}", f.tar_flag()),
                    String::new(),
                    ":".to_string(),
                ),
            }
        }
    };
    format!(
        "LC_ALL=C; export LC_ALL\n\
         {prepare}\
         exec 3<&0\n\
         (exec {command}) </dev/null &\n\
         p=$!\n\
         {{ while read -r _; do :; done <&3; kill $p; }} >/dev/null 2>&1 &\n\
         w=$!\n\
         wait $p; s=$?\n\
         kill $w 2>/dev/null\n\
         {settle}\
         [ $s -eq 0 ] || {cleanup}\n\
         exit $s\n"
    )
}

/// 执行脚本的命令；sudo 为 Some 时以 root 执行，里面是 sudo 密码，免密 sudo 时为 None。
fn command(job: &Job, sudo: Option<Option<&str>>) -> String {
    let sh = format!("sh -c {}", quote(&script(job)));
    match sudo {
        None => sh,
        Some(None) => format!("sudo -n -- {sh}"),
        Some(Some(_)) => format!("sudo -S -k -p '' -- {sh}"),
    }
}

/// 命令报的错：去掉 tar 的总结后的最后一行。
fn error_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .find(|l| !NOISE.iter().any(|n| l.contains(n)))
        .or(lines.last())
        .map(|l| l.to_string())
        .unwrap_or_default()
}

impl SshClient {
    /// 服务器上能用哪些格式压缩和解压；检查失败时都不能用。
    pub async fn archive_tools(&self) -> Tools {
        let script = probe_script();
        let run = self.exec_output("sh", script.as_bytes(), 4096);
        match tokio::time::timeout(PROBE_TIMEOUT, run).await {
            Ok(Ok(out)) => parse_tools(&String::from_utf8_lossy(&out)),
            _ => Tools::default(),
        }
    }

    /// 执行压缩或解压，等它结束。sudo 见 [`command`]。cancel 取消时结束服务器上的命令，
    /// 返回 [`SshError::Cancelled`]。
    pub async fn run_archive(
        &self,
        job: &Job,
        sudo: Option<Option<&str>>,
        cancel: &CancellationToken,
    ) -> Result<(), ArchiveError> {
        let (tx, rx) = mpsc::unbounded_channel();
        if let Some(Some(password)) = sudo {
            let _ = tx.send(format!("{password}\n").into_bytes());
        }
        let mut stderr = Vec::new();
        let code = self
            .exec_stream_input(&command(job, sudo), cancel, rx, |out, data| {
                if out == Output::Stderr && stderr.len() < STDERR_LIMIT {
                    let n = data.len().min(STDERR_LIMIT - stderr.len());
                    stderr.extend_from_slice(&data[..n]);
                }
            })
            .await?;
        drop(tx);
        match code {
            Some(0) => Ok(()),
            Some(EXISTS) => Err(ArchiveError::Exists),
            Some(code) => {
                let line = error_line(&stderr);
                Err(ArchiveError::Failed(if line.is_empty() {
                    format!("exit {code}")
                } else {
                    line
                }))
            }
            None => Err(ArchiveError::Failed(error_line(&stderr))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats() {
        assert_eq!(Format::detect("app.tar.gz"), Some((TarGz, "app")));
        assert_eq!(Format::detect("App.TGZ"), Some((TarGz, "App")));
        assert_eq!(Format::detect("a.b.tar.zst"), Some((TarZst, "a.b")));
        assert_eq!(Format::detect("log.gz"), Some((Gz, "log")));
        assert_eq!(Format::detect("x.zip"), Some((Zip, "x")));
        assert_eq!(Format::detect(".gz"), None, "只有后缀不算");
        assert_eq!(Format::detect("readme.txt"), None);
    }

    #[test]
    fn parses_tools() {
        let t = parse_tools(
            "motd\n#rt-archive\ntar\ngzip\nzip\nunzip\nzstd\npkg:dnf\nuid:1000\ntar (GNU tar) 1.34\n",
        );
        assert_eq!(t.compress, [TarGz, Zip, TarZst, Tar]);
        assert_eq!(t.extract, [Tar, TarGz, TarZst, Zip, Gz, Zst]);
        assert_eq!(t.compress_missing.get(&TarXz).unwrap(), &["xz"]);
        assert!(!t.compress_missing.contains_key(&Zip));
        assert_eq!(t.installer.as_deref(), Some("dnf"));
        assert!(!t.root);

        let busybox = parse_tools("#rt-archive\ntar\ngzip\nunzip\nzstd\npkg:apk\nuid:0\n");
        assert!(!busybox.can(TarZst, false), "BusyBox tar 不支持 -I");
        assert_eq!(
            busybox.compress_missing.get(&TarZst).unwrap(),
            &["tar"],
            "要装 GNU tar"
        );
        assert_eq!(busybox.compress_missing.get(&Zip).unwrap(), &["zip"]);
        assert!(
            !busybox.extract_missing.contains_key(&Zip),
            "解压 zip 只要 unzip"
        );
        assert!(busybox.can(Zst, true));
        assert_eq!(busybox.installer.as_deref(), Some("apk"));
        assert!(busybox.root);
        assert_eq!(
            parse_tools("#rt-archive\npkg:brew\n").installer,
            None,
            "不认识的包管理器"
        );
        assert_eq!(
            parse_tools("tar\ngzip\n"),
            Tools::default(),
            "没有标记时不解析"
        );
    }

    #[test]
    fn compress_script() {
        let job = Job::Compress {
            dir: "/srv/a b".into(),
            names: vec!["it's".into(), "-x".into()],
            format: TarGz,
            dest: "/backup".into(),
            file: "out.tar.gz".into(),
        };
        let s = script(&job);
        assert!(s.contains("mkdir -p -- '/backup' || exit 1"), "{s}");
        assert!(s.contains("cd -- '/srv/a b' || exit 1"), "{s}");
        assert!(
            s.contains(r"(exec tar -z -cf '/backup/out.tar.gz' -- 'it'\''s' './-x') </dev/null &"),
            "{s}"
        );
        assert!(
            s.contains("[ $s -eq 0 ] || rm -f -- '/backup/out.tar.gz'"),
            "{s}"
        );
        assert!(s.contains("exit 97"), "{s}");
        assert!(
            s.contains("[ $s -eq 1 ] && case $(tar --version 2>/dev/null) in *'GNU tar'*) s=0 ;; esac\n[ $s -eq 0 ] ||"),
            "只有 GNU tar 的退出码 1 算成功: {s}"
        );

        let Job::Compress {
            dir,
            names,
            dest,
            file,
            ..
        } = job
        else {
            unreachable!()
        };
        let zip = Job::Compress {
            dir,
            names,
            format: Zip,
            dest,
            file,
        };
        assert!(
            script(&zip).contains("(exec zip -r -q -y '/backup/out.tar.gz' 'it'\\''s' './-x')")
        );
        assert!(!script(&zip).contains("GNU tar"), "zip 的退出码 1 仍算失败");
    }

    #[test]
    fn extract_script() {
        let job = |format, file: &str| Job::Extract {
            archive: "/d/a.x".into(),
            format,
            dest: "/d/out".into(),
            file: file.into(),
        };
        let s = script(&job(TarXz, ""));
        assert!(s.contains("cd -- '/d/out' || exit 1"), "{s}");
        assert!(s.contains("(exec tar -J -xf '/d/a.x')"), "{s}");
        assert!(s.contains("[ $s -eq 0 ] || :"), "解压失败不删已解出的文件");
        assert!(script(&job(Zip, "")).contains("(exec unzip -o -q '/d/a.x')"));
        let gz = script(&job(Gz, "a.log"));
        assert!(gz.contains("(exec gzip -dc -- '/d/a.x' > \"$t\")"), "{gz}");
        assert!(
            gz.contains("[ $s -eq 0 ] && { mv -f -- \"$t\" 'a.log' || s=$?; }\n[ $s -eq 0 ] || rm -f -- \"$t\"\n"),
            "{gz}"
        );
        assert!(
            !gz.contains("rm -f -- 'a.log'"),
            "失败时不能删已有的同名文件"
        );
        assert!(!s.contains("GNU tar"), "解压时退出码 1 仍算失败");
    }

    #[test]
    fn sudo_commands() {
        let job = Job::Extract {
            archive: "/a.tar".into(),
            format: Tar,
            dest: "/b".into(),
            file: String::new(),
        };
        assert!(command(&job, None).starts_with("sh -c '"));
        assert!(command(&job, Some(None)).starts_with("sudo -n -- sh -c '"));
        assert!(command(&job, Some(Some("pw"))).starts_with("sudo -S -k -p '' -- sh -c '"));
        assert!(
            !command(&job, Some(Some("pw"))).contains("pw"),
            "密码不能出现在命令里"
        );
    }

    #[test]
    fn picks_error_line() {
        let tar = b"tar: x: Cannot open: Permission denied\ntar: Exiting with failure status due to previous errors\n";
        assert_eq!(error_line(tar), "tar: x: Cannot open: Permission denied");
        let gz = b"gzip: stdin: not in gzip format\ntar: Child returned status 1\ntar: Error is not recoverable: exiting now\n";
        assert_eq!(error_line(gz), "gzip: stdin: not in gzip format");
        assert_eq!(error_line(b"\n\n"), "");
    }
}
