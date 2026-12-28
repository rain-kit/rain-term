//! 更换 docker compose 服务的镜像：在配置文件里找到服务的 image 那一行，只改这一行，再用 docker compose up 重建这个服务。
//! 这样改是持久的，之后在服务器上执行 docker compose up 也不会换回去。
//! 这里定位 image 所在的行、生成在服务器上执行的脚本；脚本输出的步骤标记和更换容器镜像相同，用 docker_run::Parser 解析。
//! 不依赖 Tauri，方便单独测试。

use std::collections::HashMap;

use serde::Serialize;
use serde_yaml::Value;

use super::docker_run::{PRELUDE, quote, revision};
use super::docker_transfer::stop_fn;

pub const PROJECT_LABEL: &str = "com.docker.compose.project";
pub const SERVICE_LABEL: &str = "com.docker.compose.service";
pub const DIR_LABEL: &str = "com.docker.compose.project.working_dir";
pub const FILES_LABEL: &str = "com.docker.compose.project.config_files";
pub const ENV_FILES_LABEL: &str = "com.docker.compose.project.environment_file";
/// docker compose run 创建的临时容器是 True，不算服务的容器。
pub const ONEOFF_LABEL: &str = "com.docker.compose.oneoff";

/// 配置文件里服务的 image 那一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageLine {
    /// 从 0 开始的行号。
    pub index: usize,
    /// 整行，不含换行符。
    pub line: String,
    /// 镜像名，不含引号。
    pub value: String,
    /// 镜像名前面和后面的部分，包括引号和行尾注释。
    pub prefix: String,
    pub suffix: String,
}

impl ImageLine {
    /// 换成另一个镜像后的整行，引号和注释保持原样。
    pub fn with(&self, image: &str) -> String {
        format!("{}{image}{}", self.prefix, self.suffix)
    }
}

/// 在一个配置文件里找服务的 image 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Image(ImageLine),
    /// 镜像写成了变量，如 nginx:${TAG}。
    Variable(String),
    /// 有 image，但写法读不懂（锚点、多行、流式写法等）。
    Unsupported,
    /// 服务没有 image，只有 build。
    Build,
    /// 有这个服务，但没有 image 和 build（可能在别的配置文件里）。
    Service,
    /// 没有这个服务。
    Absent,
}

fn indent(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}

fn is_content(l: &str) -> bool {
    let t = l.trim();
    !t.is_empty() && !t.starts_with('#')
}

/// 冒号后面没有值（可以有注释）。
fn empty(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with('#')
}

/// 一个映射的开头：冒号后面没有值，或者只有锚点。
fn block_start(rest: &str) -> bool {
    empty(rest)
        || rest.strip_prefix('&').is_some_and(|r| {
            let after = r
                .split_once(char::is_whitespace)
                .map_or("", |(_, x)| x.trim_start());
            empty(after)
        })
}

/// `key: rest` 的键和冒号后面的部分；键可以加引号。t 已经去掉了前面的空格。
fn key_rest(t: &str) -> Option<(&str, &str)> {
    let (key, after) = match t.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let end = t[1..].find(q)? + 1;
            (&t[1..end], &t[end + 1..])
        }
        _ => {
            let b = t.as_bytes();
            let i = (0..b.len()).find(|&i| {
                b[i] == b':' && (i + 1 == b.len() || matches!(b[i + 1], b' ' | b'\t'))
            })?;
            (t[..i].trim_end(), &t[i..])
        }
    };
    let after = after.strip_prefix(':')?;
    if !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    Some((key, after.trim_start()))
}

/// 内容里有没有单独出现的这个词，前后不是名称里的字符。
fn mentions(lines: &[&str], word: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    lines.iter().filter(|l| is_content(l)).any(|l| {
        l.match_indices(word)
            .any(|(i, _)| !l[..i].ends_with(part) && !l[i + word.len()..].starts_with(part))
    })
}

/// 服务写成一行（`web: {image: x}`）、锚点引用或带标签时的结果：可能写了 image 的一律算读不懂，不能当成没写。
fn inline_service(rest: &str, body: &[&str]) -> Found {
    let null = matches!(
        rest.split(" #").next().unwrap_or_default().trim_end(),
        "null" | "~"
    );
    if null || (rest.starts_with('{') && !mentions(body, "image")) {
        Found::Service
    } else {
        Found::Unsupported
    }
}

/// 在配置文件里找服务的 image。只认块状写法：顶层的 services，下面一层是服务名，再下面一层是 image。
pub fn find_image(text: &str, service: &str) -> Found {
    let lines: Vec<&str> = text.lines().collect();
    let services = |l: &str| match key_rest(l.trim_end()) {
        Some(("services", r)) if indent(l) == 0 => Some(block_start(r)),
        _ => None,
    };
    let top = match lines.iter().position(|l| services(l).is_some()) {
        Some(i) if services(lines[i]) == Some(true) => i,
        inline => {
            // 整个 services 写成一行，或者整个文件是 JSON。
            let json = lines
                .iter()
                .position(|l| is_content(l))
                .filter(|&i| lines[i].trim_start().starts_with('{'));
            return match inline.or(json) {
                Some(i) if mentions(&lines[i..], service) => {
                    if mentions(&lines[i..], "image") {
                        Found::Unsupported
                    } else {
                        Found::Service
                    }
                }
                _ => Found::Absent,
            };
        }
    };

    let mut level = None;
    let mut start = None;
    for (i, l) in lines.iter().enumerate().skip(top + 1) {
        if !is_content(l) {
            continue;
        }
        let n = indent(l);
        if n == 0 || n < *level.get_or_insert(n) {
            break;
        }
        if Some(n) == level
            && let Some((k, rest)) = key_rest(l.trim())
            && k == service
        {
            if !block_start(rest) {
                let end = (i + 1..lines.len())
                    .find(|&j| is_content(lines[j]) && indent(lines[j]) <= n)
                    .unwrap_or(lines.len());
                return inline_service(rest, &lines[i..end]);
            }
            start = Some((i, n));
            break;
        }
    }
    let Some((start, svc_indent)) = start else {
        return Found::Absent;
    };

    let mut level = None;
    let mut build = false;
    let mut image = None;
    for (i, l) in lines.iter().enumerate().skip(start + 1) {
        if !is_content(l) {
            continue;
        }
        let n = indent(l);
        if n <= svc_indent {
            break;
        }
        if n != *level.get_or_insert(n) {
            continue;
        }
        match key_rest(l.trim()) {
            Some(("image", _)) if image.is_none() => image = Some(i),
            Some(("build", _)) => build = true,
            _ => {}
        }
    }
    match image {
        Some(i) => parse_value(i, lines[i]),
        None if build => Found::Build,
        None => Found::Service,
    }
}

/// 解析 image 那一行的值，记下镜像名前后的部分，替换时保留引号和注释。
fn parse_value(index: usize, line: &str) -> Found {
    let Some((_, rest)) = key_rest(line.trim_start()) else {
        return Found::Unsupported;
    };
    // rest 是 line 的结尾部分。
    let off = line.len() - rest.len();
    let (value, start, end) = match rest.chars().next() {
        None | Some('#' | '&' | '*' | '!' | '|' | '>' | '{' | '[') => return Found::Unsupported,
        Some(q @ ('"' | '\'')) => {
            let Some(close) = rest[1..].find(q).map(|i| i + 1) else {
                return Found::Unsupported;
            };
            let value = &rest[1..close];
            if (q == '"' && value.contains('\\')) || !empty(rest[close + 1..].trim_start()) {
                return Found::Unsupported;
            }
            (value, off + 1, off + close)
        }
        _ => {
            let end = [" #", "\t#"]
                .iter()
                .filter_map(|c| rest.find(c))
                .min()
                .unwrap_or(rest.len());
            let value = rest[..end].trim_end();
            (value, off, off + value.len())
        }
    };
    if value.contains('$') {
        return Found::Variable(value.to_string());
    }
    if value.is_empty() {
        return Found::Unsupported;
    }
    Found::Image(ImageLine {
        index,
        line: line.to_string(),
        value: value.to_string(),
        prefix: line[..start].to_string(),
        suffix: line[end..].to_string(),
    })
}

/// 多个配置文件按顺序合并，后面的覆盖前面的：取最后一个写了 image 的文件，返回它的序号和结果。
pub fn find_in_files(texts: &[&str], service: &str) -> (usize, Found) {
    let mut best = None;
    let mut build = false;
    for (i, t) in texts.iter().enumerate() {
        let found = find_image(t, service);
        // 行扫描不能确定 YAML 继承、带标签的覆盖、转义键等写法的最终来源。
        // 即使覆盖值碰巧等于基础值，也不能把它当作「这一层没写 image」。
        let Ok(root) = serde_yaml::from_str::<Value>(t) else {
            return (i, Found::Unsupported);
        };
        let services = root.get("services");
        let svc = services.and_then(|v| v.get(service));
        let indirect = [Some(&root), services, svc]
            .into_iter()
            .flatten()
            .any(|v| matches!(v, Value::Tagged(_)) || v.get("<<").is_some());
        let value = svc.and_then(|v| v.get("image"));
        if indirect
            || root.get("include").is_some()
            || svc.is_some_and(|v| v.get("extends").is_some())
            || match &found {
                Found::Unsupported => true,
                Found::Image(line) => value.and_then(Value::as_str) != Some(line.value.as_str()),
                Found::Variable(_) => false,
                _ => value.is_some(),
            }
        {
            return (i, Found::Unsupported);
        }
        match found {
            f @ (Found::Image(_) | Found::Variable(_)) => best = Some((i, f)),
            Found::Build => build = true,
            _ => {}
        }
    }
    best.unwrap_or((0, if build { Found::Build } else { Found::Absent }))
}

/// 以 Compose 自己渲染的完整配置为基准，仅允许指定服务的 image 发生变化。
/// 比较摘要而不把配置里的环境变量等再写进远程命令。命令替换会去掉末尾的换行。
pub fn config_revision(config: &str, changes: &[(&str, &str)]) -> Option<String> {
    let mut lines: Vec<_> = config
        .trim_end_matches('\n')
        .split('\n')
        .map(String::from)
        .collect();
    for &(service, image) in changes {
        let Found::Image(line) = find_image(config, service) else {
            return None;
        };
        lines[line.index] = line.with(image);
    }
    let expected = lines.join("\n");
    let resolved = parse_config(&expected);
    if resolved.is_empty()
        || changes
            .iter()
            .any(|&(s, image)| resolved.get(s).and_then(|r| r.image.as_deref()) != Some(image))
    {
        return None;
    }
    Some(revision(expected))
}

/// `docker compose config` 合并全部配置文件、代入变量后的一个服务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub image: Option<String>,
    /// 按配置文件应有的容器数：scale、deploy.replicas，都没写时是 1。
    pub scale: u32,
    /// 写了 container_name，只能有一个容器，不能用 --scale。
    pub fixed_name: bool,
}

/// 解析 `docker compose config` 的输出；读不懂时为空，按不知道处理。
pub fn parse_config(text: &str) -> HashMap<String, Resolved> {
    let root: Value = serde_yaml::from_str(text).unwrap_or_default();
    let count = |v: Option<&Value>| -> Option<u32> {
        let v = v?;
        v.as_u64()
            .and_then(|n| n.try_into().ok())
            .or_else(|| v.as_str()?.parse().ok())
    };
    let services = root
        .get("services")
        .and_then(Value::as_mapping)
        .into_iter()
        .flatten();
    services
        .filter_map(|(k, v)| {
            let r = Resolved {
                image: v.get("image").and_then(Value::as_str).map(String::from),
                scale: count(v.get("scale"))
                    .or_else(|| count(v.get("deploy")?.get("replicas")))
                    .unwrap_or(1),
                fixed_name: v.get("container_name").is_some_and(|n| !n.is_null()),
            };
            Some((k.as_str()?.to_string(), r))
        })
        .collect()
}

/// 重建时要不要用 --scale 保持现在的容器数 count：用 --scale 扩容过、或和配置文件不同时才需要。
/// resolved 为 None 表示不知道配置文件里的数量。
pub fn keep_scale(count: u32, resolved: Option<&Resolved>) -> Option<u32> {
    let needed = match resolved {
        Some(r) => !r.fixed_name && (count > 1 || count != r.scale),
        None => count > 1,
    };
    (count > 0 && needed).then_some(count)
}

/// 从 `docker compose config` 的标准错误里找出没有设置、被当成空字符串的变量，不重复。
/// docker compose 写作 `The \"TAG\" variable is not set.`，docker-compose 写作 `The TAG variable is not set.`。
pub fn unset_variables(stderr: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in stderr.lines() {
        let Some((before, _)) = line.split_once(" variable is not set") else {
            continue;
        };
        let name = before
            .rsplit(' ')
            .next()
            .unwrap_or_default()
            .trim_matches(['"', '\\', '\'']);
        let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if valid && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// 服务名和 compose 允许的一样，不以 - 开头，不会被当成选项。
pub fn valid_service(s: &str) -> bool {
    s.len() <= 255
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// 服务器上的 compose 命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tool {
    /// docker compose 插件。
    V2,
    /// 独立的 docker-compose 命令。
    V1,
}

/// 按原来的方式执行 docker compose：同一个项目名、工作目录、配置文件和环境变量文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub tool: Tool,
    pub name: String,
    pub dir: String,
    pub files: Vec<String>,
    pub env_files: Vec<String>,
}

/// compose 命令的全局参数，docker compose 和 docker-compose 相同。
pub fn global_args(name: &str, dir: &str, files: &[String], env_files: &[String]) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-p".into(),
        name.into(),
        "--project-directory".into(),
        dir.into(),
    ];
    for f in files {
        a.extend(["-f".into(), f.clone()]);
    }
    for f in env_files {
        a.extend(["--env-file".into(), f.clone()]);
    }
    a
}

impl Project {
    fn global_args(&self) -> Vec<String> {
        global_args(&self.name, &self.dir, &self.files, &self.env_files)
    }

    /// 给用户看的 compose 命令开头，不含 sudo 和 up 的参数。
    pub fn base(&self) -> Vec<String> {
        let tool: &[&str] = match self.tool {
            Tool::V2 => &["docker", "compose"],
            Tool::V1 => &["docker-compose"],
        };
        let mut w: Vec<String> = tool.iter().map(|s| s.to_string()).collect();
        w.extend(self.global_args());
        w
    }
}

/// 只重建这些服务，不动它们依赖的服务；start 为 false 时只创建不启动（原来没在运行的服务）。
/// scales 是要保持的容器数，见 [`keep_scale`]；里面不属于 services 的忽略。
pub fn up_args(services: &[&str], scales: &[(&str, u32)], start: bool) -> Vec<String> {
    let mode = if start { "-d" } else { "--no-start" };
    let mut a: Vec<String> = ["up", mode, "--no-deps", "--no-build", "--pull", "never"]
        .map(String::from)
        .into();
    for (s, n) in scales.iter().filter(|(s, _)| services.contains(s)) {
        a.extend(["--scale".into(), format!("{s}={n}")]);
    }
    a.extend(services.iter().map(|s| s.to_string()));
    a
}

/// 配置文件里的路径：旧版 docker-compose 记的是相对工作目录的路径。
pub fn absolute(path: &str, dir: &str) -> String {
    if path.starts_with('/') || dir.is_empty() {
        path.to_string()
    } else {
        format!("{}/{path}", dir.trim_end_matches('/'))
    }
}

/// 只改 lines 列出的行（空格分隔），并确认这些行还是打开弹窗时看到的内容（环境变量 O行号），改成 R行号；保留 Windows 换行符。
/// 最后多输出一个 "."，命令替换不会去掉文件末尾的空行，写回前再去掉它。
const EDIT_AWK: &str = r#"BEGIN { k = split(lines, a, " "); for (i = 1; i <= k; i++) want[a[i]] = 1 }
{ l = $0; cr = ""; if (sub(/\r$/, "", l)) cr = "\r" }
(NR in want) { if (l != ENVIRON["O" NR]) exit 3; printf "%s%s\n", ENVIRON["R" NR], cr; hit++; next }
{ print }
END { if (hit != k) exit 3; print "." }"#;

/// 一个配置文件里要改的行：每一项是 image 那一行和新镜像。
pub struct FileEdit<'a> {
    pub file: &'a str,
    pub backup: &'a str,
    pub lines: Vec<(&'a ImageLine, &'a str)>,
}

pub struct Target<'a> {
    pub service: &'a str,
    pub old_ref: &'a str,
    pub old_id: &'a str,
    pub new_ref: &'a str,
    pub count: usize,
}

// before：拉取后、写文件前；deploy/restore：两次 up 前；after/restored：两次 up 后。
// 配置只在服务器上做摘要，不把可能含有敏感内容的配置输出到任务日志。
const VERIFY: &str = r#"check_config() {
  cfg=$(compose config) || return 1
  hash=$(printf '%s' "$cfg" | sha256sum) || return 1
  [ "${hash%% *}" = "$1" ]
}
check_service() {
  svc=$1; ref=$2; expected=$3; count=$4; mode=$5
  case "$phase" in
    deploy|after) ref=$6; expected=$7 ;;
  esac
  current=$(image_id "$ref") && [ -n "$expected" ] && [ "$current" = "$expected" ] || return 1
  case "$phase" in
    deploy) current=$(image_id "$2") && [ "$current" = "$3" ]; return $? ;;
    restore) return 0 ;;
  esac
  ids=$(replicas "$svc") || return 1
  set -- $ids
  [ "$#" = "$count" ] || return 1
  for c in $ids; do
    row=$($D inspect --type container --format '{{.Image}} {{.Config.Image}} {{.State.Status}} {{.RestartCount}} {{.State.Running}} {{.State.Restarting}} {{.State.ExitCode}}' -- "$c") || return 1
    set -- $row
    [ "$#" = 7 ] && [ "$1" = "$expected" ] && [ "$2" = "$ref" ] || return 1
    case "$mode:$3" in
      stopped:created|stopped:exited) continue ;;
      running:running) [ "$phase" = before ] || [ "$4" = 0 ] && continue ;;
    esac
    if [ "$phase" = after ] && [ "$mode" = running ]; then
      say "$M state $5 $6 $7 $4"
      l=$($D logs --tail 20 -- "$c" 2>&1); say "$M logs"; [ -z "$l" ] || printf '%s\n' "$l"; say "$M endlogs"
    fi
    return 1
  done
}
verify() {
  phase=$1
  case "$phase" in deploy|after) want=$after ;; *) want=$before ;; esac
  check_config "$want" || { say "$M configMismatch"; return 1; }
"#;

const ROLLBACK: &str = r#"}
rollback() {
  say "$M rollback"
  restore
  if [ -z "$ok" ]; then
    say "$M unrestored"
  elif ! verify restore; then
    say "$M filesRestored"
  elif ! e=$(up 2>&1); then
    errs "$e"; say "$M filesRestored"
  else
    wait_running
    if verify restored; then say "$M restored"; else say "$M filesRestored"; fi
  fi
  exit 1
}
fail_edit() {
  errs "$1"; say "$M fail edit"; say "$M rollback"
  restore
  if [ -n "$ok" ]; then say "$M restored"; else say "$M unrestored"; fi
  exit 1
}
"#;

/// 生成执行脚本需要的信息。
pub struct Script<'a> {
    /// 每次随机生成的前缀，后端按它识别步骤。
    pub marker: &'a str,
    pub sudo: bool,
    pub project: &'a Project,
    pub targets: &'a [Target<'a>],
    pub config_before: &'a str,
    pub config_after: &'a str,
    /// 要拉取的新镜像，不重复。
    pub images: &'a [&'a str],
    pub edits: &'a [FileEdit<'a>],
    /// 更换镜像的服务：原来在运行的重建后启动并检查，没在运行的只重建。
    pub running: &'a [&'a str],
    pub stopped: &'a [&'a str],
    /// 重建和回滚时要保持的容器数。
    pub scales: &'a [(&'a str, u32)],
}

impl Script<'_> {
    pub fn render(&self) -> String {
        let p = self.project;
        let docker = if self.sudo {
            "sudo -n docker"
        } else {
            "docker"
        };
        let sudo = if self.sudo { "sudo -n" } else { "" };
        let words = |w: &[String]| w.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ");
        let tool = match p.tool {
            Tool::V2 => "$D compose",
            Tool::V1 => "$S docker-compose",
        };
        let filter = |k: &str, v: &str| format!("--filter {}", quote(&format!("label={k}={v}")));
        let mut s = format!(
            "M={}\nD={}\nS={}\nimg={}\ncompose() {{ {tool} {} \"$@\"; }}\n",
            quote(self.marker),
            quote(docker),
            quote(sudo),
            quote(&self.images.join(" ")),
            words(&p.global_args()),
        );
        for (i, e) in self.edits.iter().enumerate() {
            s.push_str(&format!(
                "f{i}={}\nk{i}={}\nb{i}=\n",
                quote(e.file),
                quote(e.backup)
            ));
        }
        s.push_str(stop_fn(self.sudo));
        s.push_str("\nimage_id() { $D image inspect --format '{{.Id}}' -- \"$1\"; }\npulled() {\n  case \"$1\" in\n");
        for (i, image) in self.images.iter().enumerate() {
            s.push_str(&format!(
                "    {}) new_id{i}=$(image_id \"$1\") && [ -n \"$new_id{i}\" ] ;;\n",
                quote(image)
            ));
        }
        s.push_str("    *) return 1 ;;\n  esac\n}\n");
        s.push_str(PRELUDE);
        s.push_str(&format!(
            "before={}\nafter={}\nwait_running() {{ {}; }}\nreplicas() {{ $D ps -aq --no-trunc {} {} --filter \"label={SERVICE_LABEL}=$1\"; }}\n",
            quote(self.config_before), quote(self.config_after),
            if self.running.is_empty() { ":" } else { "sleep 5" },
            filter(PROJECT_LABEL, &p.name), filter(ONEOFF_LABEL, "False")
        ));
        s.push_str(VERIFY);
        for t in self.targets {
            let i = self
                .images
                .iter()
                .position(|&image| image == t.new_ref)
                .unwrap();
            let mode = if self.running.contains(&t.service) {
                "running"
            } else {
                "stopped"
            };
            s.push_str(&format!(
                "  check_service {} {} {} {} {mode} {} \"$new_id{i}\" || {{ say \"$M serviceMismatch $svc\"; return 1; }}\n",
                quote(t.service), quote(t.old_ref), quote(t.old_id), t.count, quote(t.new_ref)
            ));
        }

        // 恢复已经备份过的配置文件，全部恢复成功时 ok 不为空。
        s.push_str(
            "}\nremaining() { $S test -f \"$1\" && say \"$M backup $1\"; }\nrestore() {\n  ok=1\n",
        );
        for i in 0..self.edits.len() {
            s.push_str(&format!(
                r#"  if [ -n "$b{i}" ]; then
    if e=$($S cp -- "$k{i}" "$f{i}" 2>&1); then
      $S rm -f -- "$k{i}" || remaining "$k{i}"
    else
      ok=; errs "$e"; remaining "$k{i}"
    fi
  fi
"#
            ));
        }
        s.push_str("}\nup() {\n");
        if !self.running.is_empty() {
            s.push_str(&format!(
                "  compose {} || return 1\n",
                words(&up_args(self.running, self.scales, true))
            ));
        }
        if !self.stopped.is_empty() {
            s.push_str(&format!(
                "  compose {} || return 1\n",
                words(&up_args(self.stopped, self.scales, false))
            ));
        }
        s.push_str(ROLLBACK);

        // 先备份；改写时用 tee 写回原文件，保留文件的属主和权限。不用临时文件，/tmp 不可写时也能改。
        s.push_str("say \"$M step edit\"\nverify before || fail_edit ''\n");
        for (i, e) in self.edits.iter().enumerate() {
            let nums: Vec<String> = e
                .lines
                .iter()
                .map(|(l, _)| (l.index + 1).to_string())
                .collect();
            let env: Vec<String> = e
                .lines
                .iter()
                .map(|(l, image)| {
                    format!(
                        "O{n}={} R{n}={}",
                        quote(&l.line),
                        quote(&l.with(image)),
                        n = l.index + 1
                    )
                })
                .collect();
            s.push_str(&format!(
                "e=$($S cp -p -- \"$f{i}\" \"$k{i}\" 2>&1) || fail_edit \"$e\"\nb{i}=1\n\
                 if new=$($S cat -- \"$k{i}\" | {} awk -v lines={} '{EDIT_AWK}'); then e=$(printf '%s' \"${{new%.}}\" | $S tee -- \"$f{i}\" 2>&1 >/dev/null) || fail_edit \"$e\"; \
                 else fail_edit {}; fi\n",
                env.join(" "),
                quote(&nums.join(" ")),
                quote(&format!("line {} of {} has changed", nums.join(", "), e.file)),
            ));
        }

        s.push_str(
            r#"verify deploy || fail_edit ''
say "$M step up"
e=$(up 2>&1) || { errs "$e"; say "$M fail up"; rollback; }
say "$M step check"
wait_running
verify after || { say "$M fail check"; rollback; }
say "$M step cleanup"
"#,
        );
        for i in 0..self.edits.len() {
            s.push_str(&format!("$S rm -f -- \"$k{i}\" || remaining \"$k{i}\"\n"));
        }
        s.push_str("say \"$M done\"\n");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "\
# 网站
name: site
services:
  web:   # 前端
    image: nginx:1.25   # 跟随上游
    ports:
      - \"80:80\"
    environment:
      image: not-this
  'api':
    build: ./api
  db: &db
    image: \"postgres:16\"
  cache:
    image: 'redis:${REDIS_TAG}'
  worker:
    image:
      - x
volumes:
  data:
";

    fn image(f: Found) -> ImageLine {
        match f {
            Found::Image(l) => l,
            f => panic!("{f:?}"),
        }
    }

    #[test]
    fn finds_image_lines() {
        let l = image(find_image(FILE, "web"));
        assert_eq!(l.index, 4);
        assert_eq!(l.value, "nginx:1.25");
        assert_eq!(l.with("nginx:1.27"), "    image: nginx:1.27   # 跟随上游");

        let l = image(find_image(FILE, "db"));
        assert_eq!(l.value, "postgres:16");
        assert_eq!(
            l.with("postgres:17"),
            "    image: \"postgres:17\"",
            "保留引号"
        );

        assert_eq!(
            find_image(FILE, "api"),
            Found::Build,
            "带引号的服务名，只有 build"
        );
        assert_eq!(
            find_image(FILE, "cache"),
            Found::Variable("redis:${REDIS_TAG}".into())
        );
        assert_eq!(find_image(FILE, "worker"), Found::Unsupported);
        assert_eq!(
            find_image(FILE, "data"),
            Found::Absent,
            "volumes 下面的不算"
        );
        assert_eq!(find_image(FILE, "ports"), Found::Absent);
        assert_eq!(
            find_image("services: {web: {image: x}}\n", "web"),
            Found::Unsupported
        );
        assert_eq!(find_image("version: '3'\n", "web"), Found::Absent);

        let crlf = "services:\r\n    web:\r\n        image: 'a/b:1'\r\n";
        let l = image(find_image(crlf, "web"));
        assert_eq!((l.index, l.line.as_str()), (2, "        image: 'a/b:1'"));
    }

    #[test]
    fn inline_styles_are_not_ignored() {
        let find = |body: &str| {
            find_image(
                &format!("services:\n  db:\n    image: x\n{body}\n  api:\n    image: y\n"),
                "web",
            )
        };
        for body in [
            "  web: {image: nginx:1.26}",
            "  \"web\": { ports: [\"80:80\"], \"image\": nginx }",
            "  web: {\n      image: nginx:1.26\n    }",
            "  web: *base",
            "  web: &w {image: nginx}",
            "  web: !override",
        ] {
            assert_eq!(find(body), Found::Unsupported, "{body}");
        }
        for body in [
            "  web: {ports: [\"80:80\"]}",
            "  web: { labels: { my-image: x } }",
            "  web: null",
            "  web: ~  # 空",
        ] {
            assert_eq!(find(body), Found::Service, "{body}");
        }
        assert_eq!(find("  web2: {image: x}"), Found::Absent);

        let json = "{\n  \"services\": {\n    \"web\": { \"image\": \"nginx\" }\n  }\n}\n";
        assert_eq!(find_image(json, "web"), Found::Unsupported);
        assert_eq!(find_image(json, "db"), Found::Absent);
        assert_eq!(
            find_image("services: {web: {ports: [80]}}\n", "web"),
            Found::Service
        );

        let base = "services:\n  web:\n    image: nginx:1.25\n";
        let (i, f) = find_in_files(&[base, "services:\n  web: {image: nginx:1.26}\n"], "web");
        assert_eq!(
            (i, f),
            (1, Found::Unsupported),
            "后面的文件覆盖了 image，不能去改前面的"
        );
        assert_eq!(
            find_in_files(&[base, "services:\n  web: {ports: [80]}\n"], "web").0,
            0
        );
    }

    #[test]
    fn resolved_config() {
        let c = parse_config(
            "name: site\nservices:\n  web:\n    image: nginx:1.25\n    scale: 3\n  db:\n    image: postgres\n    deploy:\n      replicas: 2\n  one:\n    build: .\n    container_name: one\n",
        );
        assert_eq!(
            c["web"],
            Resolved {
                image: Some("nginx:1.25".into()),
                scale: 3,
                fixed_name: false
            }
        );
        assert_eq!(c["db"].scale, 2);
        assert_eq!(
            c["one"],
            Resolved {
                image: None,
                scale: 1,
                fixed_name: true
            }
        );
        assert!(parse_config("").is_empty());
        assert!(parse_config("a: [").is_empty());

        assert_eq!(keep_scale(3, Some(&c["web"])), Some(3));
        assert_eq!(
            keep_scale(1, Some(&c["web"])),
            Some(1),
            "现在的数量比配置文件里少"
        );
        assert_eq!(keep_scale(1, Some(&c["one"])), None);
        assert_eq!(
            keep_scale(2, Some(&c["one"])),
            None,
            "固定了容器名时不能用 --scale"
        );
        assert_eq!(keep_scale(1, None), None);
        assert_eq!(keep_scale(2, None), Some(2));
        assert_eq!(keep_scale(0, Some(&c["web"])), None);
    }

    #[test]
    fn finds_unset_variables() {
        let v2 = r#"time="2026-12-25T10:08:10Z" level=warning msg="The \"DB_PASS\" variable is not set. Defaulting to a blank string."
time="2026-12-25T10:08:10Z" level=warning msg="The \"DB_PASS\" variable is not set. Defaulting to a blank string."
time="2026-12-25T10:08:10Z" level=warning msg="/srv/compose.yaml: the attribute `version` is obsolete""#;
        assert_eq!(unset_variables(v2), vec!["DB_PASS"]);
        let v1 = "WARNING: The TAG variable is not set. Defaulting to a blank string.\nWARNING: The DB_PASS variable is not set. Defaulting to a blank string.\n";
        assert_eq!(unset_variables(v1), vec!["TAG", "DB_PASS"]);
        assert!(unset_variables("").is_empty());
    }

    #[test]
    fn later_files_override() {
        let base = "services:\n  web:\n    image: nginx:1.25\n";
        for inherited in [
            "x-defaults: &defaults\n  image: nginx:1.25\nservices:\n  web:\n    <<: *defaults\n",
            "x-defaults: &defaults {image: nginx:1.25}\nservices:\n  web: {<<: *defaults}\n",
            "services:\n  web:\n    extends: base\n",
            "services:\n  web:\n    \"im\\u0061ge\": nginx:1.25\n",
        ] {
            assert_eq!(
                find_in_files(&[base, inherited], "web"),
                (1, Found::Unsupported)
            );
        }
        let over = "services:\n  web:\n    ports: [\"80:80\"]\n";
        let pin = "services:\n  web:\n    image: nginx:1.26\n";
        assert_eq!(find_in_files(&[base, over], "web").0, 0);
        let (i, f) = find_in_files(&[base, pin, over], "web");
        assert_eq!((i, image(f).value.as_str()), (1, "nginx:1.26"));
        assert_eq!(
            find_in_files(&["services:\n  web:\n    build: .\n", over], "web").1,
            Found::Build
        );
        assert_eq!(find_in_files(&[over], "web").1, Found::Absent);
    }

    #[test]
    fn checks_whole_merged_config() {
        let config = "services:\n  web:\n    image: nginx:1.25\n  api:\n    image: nginx:1.25\n";
        let wanted = config_revision(config, &[("web", "nginx:1.27")]).unwrap();
        assert_eq!(
            wanted,
            config_revision(&config.replacen("1.25", "1.27", 1), &[]).unwrap()
        );
        assert_ne!(wanted, config_revision(config, &[]).unwrap());
        assert_ne!(
            wanted,
            config_revision(&config.replace("1.25", "1.27"), &[]).unwrap()
        );
        assert!(config_revision(config, &[("unknown", "nginx:1.27")]).is_none());
    }

    fn project(tool: Tool) -> Project {
        Project {
            tool,
            name: "site".into(),
            dir: "/srv/site".into(),
            files: vec![
                "/srv/site/compose.yaml".into(),
                "/srv/site/compose.prod.yaml".into(),
            ],
            env_files: vec!["/srv/site/.env".into()],
        }
    }

    #[test]
    fn commands() {
        assert_eq!(
            project(Tool::V2).base().join(" "),
            "docker compose -p site --project-directory /srv/site -f /srv/site/compose.yaml -f /srv/site/compose.prod.yaml --env-file /srv/site/.env"
        );
        assert!(
            project(Tool::V1)
                .base()
                .join(" ")
                .starts_with("docker-compose -p site")
        );
        assert_eq!(
            up_args(&["web", "db"], &[], true).join(" "),
            "up -d --no-deps --no-build --pull never web db"
        );
        assert_eq!(
            up_args(&["web"], &[("db", 2), ("web", 3)], false).join(" "),
            "up --no-start --no-deps --no-build --pull never --scale web=3 web"
        );
        assert_eq!(
            absolute("docker-compose.yml", "/srv/site/"),
            "/srv/site/docker-compose.yml"
        );
        assert_eq!(absolute("/a/b.yml", "/srv"), "/a/b.yml");
        assert!(valid_service("web_1.x-y"));
        assert!(!valid_service("-f"));
        assert!(!valid_service("a b"));
    }

    #[test]
    #[cfg(any(target_os = "linux", windows))]
    fn verifies_deploy_and_rollback_with_mock_cli() {
        use std::{fs, process::Command};
        // Windows 开发机可以把 Git 的 sh 放进 PATH；Linux CI 始终执行。
        if cfg!(windows)
            && Command::new("sh")
                .args(["-c", "command -v sha256sum"])
                .output()
                .is_err()
        {
            return;
        }
        let old = "services:\n  web:\n    image: nginx:1\n";
        let line = image(find_image(old, "web"));
        let s = Script {
            marker: "#r",
            sudo: false,
            project: &project(Tool::V2),
            targets: &[Target {
                service: "web",
                old_ref: "nginx:1",
                old_id: "old",
                new_ref: "nginx:2",
                count: 1,
            }],
            config_before: &config_revision(old, &[]).unwrap(),
            config_after: &config_revision(old, &[("web", "nginx:2")]).unwrap(),
            images: &["nginx:2"],
            edits: &[FileEdit {
                file: "config",
                backup: "backup",
                lines: vec![(&line, "nginx:2")],
            }],
            running: &["web"],
            stopped: &[],
            scales: &[],
        }
        .render();
        // 不执行拉取或真正的 Docker。只在临时目录里模拟 config、up 和 inspect。
        let body = s
            .replace("D='docker'", "D=mock_cli")
            .replace("sleep 5", ":");
        let (init, _) = body.split_once("exec 3<&0").unwrap();
        let (_, run) = body.split_once("exec 3<&- </dev/null").unwrap();
        assert!(init.contains("D=mock_cli"));
        let mock = r#"
mock_cli() {
  case "$*" in
    image*nginx:1) echo old ;;
    image*nginx:2) echo new ;;
    ps*) echo cid ;;
    inspect*)
      if [ -f deployed ] && [ "$scenario" != wrong ]; then echo "new nginx:2 running 0 true false 0"
      else echo "old nginx:1 running 0 true false 0"; fi ;;
    compose*config)
      if [ "$scenario" = override ] && [ -f backup ]; then cat backup; else cat config; fi ;;
    compose*" up "*)
      if [ -f backup ]; then
        touch deployed
        case "$scenario" in rollback|failed|moved) echo deploy-failed >&2; return 1 ;; esac
      else
        case "$scenario" in
          failed) echo rollback-failed >&2; return 1 ;;
          moved) : ;;
          *) rm -f deployed ;;
        esac
      fi ;;
    *) return 1 ;;
  esac
}
pulled nginx:2 || exit 2
"#;
        for (scenario, status) in [
            ("success", "done"),
            ("override", "fail edit"),
            ("wrong", "fail check"),
            ("rollback", "restored"),
            ("failed", "filesRestored"),
            ("moved", "filesRestored"),
        ] {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("config"), old).unwrap();
            let out = Command::new("sh")
                .arg("-c")
                .arg(format!("{init}{mock}{run}"))
                .current_dir(&dir)
                .env("scenario", scenario)
                .output()
                .unwrap();
            let config = fs::read_to_string(dir.join("config")).unwrap();
            let backup = dir.join("backup").exists();
            fs::remove_dir_all(&dir).unwrap();
            let log = String::from_utf8_lossy(&out.stdout);
            assert!(
                log.contains(&format!("#r {status}\n")),
                "{scenario}: {log} {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(!backup);
            if scenario != "success" {
                assert_eq!(config, old);
            }
            if scenario == "override" {
                assert!(!log.contains("step up"));
            }
            if scenario == "failed" {
                assert!(log.contains("rollback-failed"));
            }
        }
    }

    #[test]
    fn script() {
        let p = project(Tool::V2);
        let web = image(find_image(FILE, "web"));
        let db = image(find_image(FILE, "db"));
        let targets = [
            Target {
                service: "web",
                old_ref: "nginx:1.25",
                old_id: "old1",
                new_ref: "nginx:1.27",
                count: 3,
            },
            Target {
                service: "db",
                old_ref: "postgres:16",
                old_id: "old2",
                new_ref: "postgres:17",
                count: 1,
            },
        ];
        let edits = [FileEdit {
            file: "/srv/site/compose.yaml",
            backup: "/srv/site/compose.yaml.20261212.bak",
            lines: vec![(&web, "nginx:1.27"), (&db, "postgres:17")],
        }];
        let s = Script {
            marker: "#rt-1",
            sudo: true,
            project: &p,
            config_before: "before",
            config_after: "after",
            targets: &targets,
            images: &["nginx:1.27", "postgres:17"],
            edits: &edits,
            running: &["web"],
            stopped: &["db"],
            scales: &[("web", 3)],
        }
        .render();
        assert!(s.contains("D='sudo -n docker'\nS='sudo -n'\nimg='nginx:1.27 postgres:17'\n"));
        assert!(s.contains("compose() { $D compose '-p' 'site' '--project-directory' '/srv/site' '-f' '/srv/site/compose.yaml'"));
        assert!(
            s.contains("$D pull -- \"$i\""),
            "先用 docker pull 逐个拉取新镜像，可以取消"
        );
        assert!(s.contains("e=$($S cp -p -- \"$f0\" \"$k0\" 2>&1) || fail_edit"));
        assert!(s.contains(
            "O5='    image: nginx:1.25   # 跟随上游' R5='    image: nginx:1.27   # 跟随上游' O13='    image: \"postgres:16\"' R13='    image: \"postgres:17\"' awk -v lines='5 13' '"
        ));
        assert!(
            s.contains("printf '%s' \"${new%.}\" | $S tee -- \"$f0\""),
            "不用临时文件，用 tee 写回保留属主和权限"
        );
        assert!(s.contains("  compose 'up' '-d' '--no-deps' '--no-build' '--pull' 'never' '--scale' 'web=3' 'web' || return 1\n  compose 'up' '--no-start' '--no-deps' '--no-build' '--pull' 'never' 'db' || return 1\n"));
        assert!(s.contains(
            "check_service 'web' 'nginx:1.25' 'old1' 3 running 'nginx:1.27' \"$new_id0\""
        ));
        assert!(s.contains(
            "check_service 'db' 'postgres:16' 'old2' 1 stopped 'postgres:17' \"$new_id1\""
        ));
        assert!(s.contains("--filter 'label=com.docker.compose.oneoff=False' --filter \"label=com.docker.compose.service=$1\""));
        assert!(s.contains("$S rm -f -- \"$k0\" || remaining \"$k0\""));

        let s = Script {
            marker: "#rt-1",
            sudo: false,
            project: &project(Tool::V1),
            config_before: "before",
            config_after: "after",
            targets: &targets[..1],
            images: &["nginx:1.27"],
            edits: &edits[..],
            running: &[],
            stopped: &["web"],
            scales: &[],
        }
        .render();
        assert!(s.contains("S=''\n"));
        assert!(s.contains("compose() { $S docker-compose '-p'"));
        assert!(
            s.contains("step check") && !s.contains("sleep 5"),
            "停止的容器也要核对镜像和状态"
        );
    }
}
