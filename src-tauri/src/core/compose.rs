//! 更换 docker compose 服务的镜像：在配置文件里找到服务的 image 那一行，只改这一行，再用 docker compose up 重建这个服务。
//! 这样改是持久的，之后在服务器上执行 docker compose up 也不会换回去。
//! 这里定位 image 所在的行、生成在服务器上执行的脚本；脚本输出的步骤标记和更换容器镜像相同，用 docker_run::Parser 解析。
//! 不依赖 Tauri，方便单独测试。

use serde::Serialize;

use super::docker_run::{PRELUDE, quote};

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
            let after = r.split_once(char::is_whitespace).map_or("", |(_, x)| x.trim_start());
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
            let i = (0..b.len()).find(|&i| b[i] == b':' && (i + 1 == b.len() || matches!(b[i + 1], b' ' | b'\t')))?;
            (t[..i].trim_end(), &t[i..])
        }
    };
    let after = after.strip_prefix(':')?;
    if !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    Some((key, after.trim_start()))
}

/// 在配置文件里找服务的 image。只认块状写法：顶层的 services，下面一层是服务名，再下面一层是 image。
pub fn find_image(text: &str, service: &str) -> Found {
    let lines: Vec<&str> = text.lines().collect();
    let Some(top) = lines.iter().position(|l| {
        indent(l) == 0 && matches!(key_rest(l.trim_end()), Some((k, r)) if k == "services" && block_start(r))
    }) else {
        return Found::Absent;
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
        if Some(n) == level && matches!(key_rest(l.trim()), Some((k, r)) if k == service && block_start(r)) {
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
            let end = [" #", "\t#"].iter().filter_map(|c| rest.find(c)).min().unwrap_or(rest.len());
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
        match find_image(t, service) {
            f @ (Found::Image(_) | Found::Variable(_) | Found::Unsupported) => best = Some((i, f)),
            Found::Build => build = true,
            _ => {}
        }
    }
    best.unwrap_or((0, if build { Found::Build } else { Found::Absent }))
}

/// 服务名和 compose 允许的一样，不以 - 开头，不会被当成选项。
pub fn valid_service(s: &str) -> bool {
    s.len() <= 255
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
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

impl Project {
    fn global_args(&self) -> Vec<String> {
        let mut a = vec!["-p".into(), self.name.clone(), "--project-directory".into(), self.dir.clone()];
        for f in &self.files {
            a.extend(["-f".into(), f.clone()]);
        }
        for f in &self.env_files {
            a.extend(["--env-file".into(), f.clone()]);
        }
        a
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
pub fn up_args(services: &[&str], start: bool) -> Vec<String> {
    let mode = if start { "-d" } else { "--no-start" };
    let mut a: Vec<String> = vec!["up".into(), mode.into(), "--no-deps".into()];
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

/// 生成执行脚本需要的信息。
pub struct Script<'a> {
    /// 每次随机生成的前缀，后端按它识别步骤。
    pub marker: &'a str,
    pub sudo: bool,
    pub project: &'a Project,
    /// 要拉取的新镜像，不重复。
    pub images: &'a [&'a str],
    pub edits: &'a [FileEdit<'a>],
    /// 更换镜像的服务：原来在运行的重建后启动并检查，没在运行的只重建。
    pub running: &'a [&'a str],
    pub stopped: &'a [&'a str],
}

impl Script<'_> {
    pub fn render(&self) -> String {
        let p = self.project;
        let docker = if self.sudo { "sudo -n docker" } else { "docker" };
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
            s.push_str(&format!("f{i}={}\nk{i}={}\nb{i}=\n", quote(e.file), quote(e.backup)));
        }
        s.push_str(PRELUDE);

        // 恢复已经备份过的配置文件，全部恢复成功时 ok 不为空。
        s.push_str("restore() {\n  ok=1\n");
        for i in 0..self.edits.len() {
            s.push_str(&format!(
                "  [ -z \"$b{i}\" ] || {{ if $S cp -- \"$k{i}\" \"$f{i}\" >/dev/null 2>&1; then $S rm -f -- \"$k{i}\"; else ok=; fi; }}\n"
            ));
        }
        s.push_str("}\nup() {\n");
        if !self.running.is_empty() {
            s.push_str(&format!("  compose {} || return 1\n", words(&up_args(self.running, true))));
        }
        if !self.stopped.is_empty() {
            s.push_str(&format!("  compose {} || return 1\n", words(&up_args(self.stopped, false))));
        }
        s.push_str(
            "}\nrollback() {\n  say \"$M rollback\"\n  restore\n  \
             if [ -n \"$ok\" ] && up >/dev/null 2>&1; then say \"$M restored\"; else say \"$M unrestored\"; fi\n  exit 1\n}\n\
             fail_edit() { errs \"$1\"; restore; if [ -n \"$ok\" ]; then say \"$M restored\"; else say \"$M unrestored\"; fi; say \"$M fail edit\"; exit 1; }\n",
        );

        // 先备份；改写时用 tee 写回原文件，保留文件的属主和权限。不用临时文件，/tmp 不可写时也能改。
        s.push_str("say \"$M step edit\"\n");
        for (i, e) in self.edits.iter().enumerate() {
            let nums: Vec<String> = e.lines.iter().map(|(l, _)| (l.index + 1).to_string()).collect();
            let env: Vec<String> = e
                .lines
                .iter()
                .map(|(l, image)| format!("O{n}={} R{n}={}", quote(&l.line), quote(&l.with(image)), n = l.index + 1))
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

        s.push_str("say \"$M step up\"\ne=$(up 2>&1) || { errs \"$e\"; say \"$M fail up\"; rollback; }\n");

        if !self.running.is_empty() {
            s.push_str(&format!(
                r#"say "$M step check"
sleep 5
for s in {}; do
ids=$($D ps -aq --no-trunc {} {} --filter "label={SERVICE_LABEL}=$s" 2>/dev/null)
[ -n "$ids" ] || {{ say "$M err no container of service $s is running"; say "$M fail check"; rollback; }}
for c in $ids; do
  st=$($D inspect --type container --format '{{{{.State.Running}}}} {{{{.State.Restarting}}}} {{{{.State.ExitCode}}}} {{{{.RestartCount}}}}' -- "$c" 2>/dev/null)
  case "$st" in
    "true false "*" 0") ;;
    *) say "$M state $st"; l=$($D logs --tail 20 -- "$c" 2>&1); say "$M logs"; [ -z "$l" ] || printf '%s\n' "$l"; say "$M endlogs"
       say "$M fail check"; rollback ;;
  esac
done
done
"#,
                words(&self.running.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
                filter(PROJECT_LABEL, &p.name),
                filter(ONEOFF_LABEL, "False"),
            ));
        }

        s.push_str("say \"$M step cleanup\"\nleft=\n");
        for i in 0..self.edits.len() {
            s.push_str(&format!("e=$($S rm -f -- \"$k{i}\" 2>&1 >/dev/null) || {{ errs \"$e\"; left=1; }}\n"));
        }
        s.push_str("[ -z \"$left\" ] || say \"$M leftover\"\nsay \"$M done\"\n");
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
        assert_eq!(l.with("postgres:17"), "    image: \"postgres:17\"", "保留引号");

        assert_eq!(find_image(FILE, "api"), Found::Build, "带引号的服务名，只有 build");
        assert_eq!(find_image(FILE, "cache"), Found::Variable("redis:${REDIS_TAG}".into()));
        assert_eq!(find_image(FILE, "worker"), Found::Unsupported);
        assert_eq!(find_image(FILE, "data"), Found::Absent, "volumes 下面的不算");
        assert_eq!(find_image(FILE, "ports"), Found::Absent);
        assert_eq!(find_image("services: {web: {image: x}}\n", "web"), Found::Absent);
        assert_eq!(find_image("version: '3'\n", "web"), Found::Absent);

        let crlf = "services:\r\n    web:\r\n        image: 'a/b:1'\r\n";
        let l = image(find_image(crlf, "web"));
        assert_eq!((l.index, l.line.as_str()), (2, "        image: 'a/b:1'"));
    }

    #[test]
    fn later_files_override() {
        let base = "services:\n  web:\n    image: nginx:1.25\n";
        let over = "services:\n  web:\n    ports: [\"80:80\"]\n";
        let pin = "services:\n  web:\n    image: nginx:1.26\n";
        assert_eq!(find_in_files(&[base, over], "web").0, 0);
        let (i, f) = find_in_files(&[base, pin, over], "web");
        assert_eq!((i, image(f).value.as_str()), (1, "nginx:1.26"));
        assert_eq!(find_in_files(&["services:\n  web:\n    build: .\n", over], "web").1, Found::Build);
        assert_eq!(find_in_files(&[over], "web").1, Found::Absent);
    }

    fn project(tool: Tool) -> Project {
        Project {
            tool,
            name: "site".into(),
            dir: "/srv/site".into(),
            files: vec!["/srv/site/compose.yaml".into(), "/srv/site/compose.prod.yaml".into()],
            env_files: vec!["/srv/site/.env".into()],
        }
    }

    #[test]
    fn commands() {
        assert_eq!(
            project(Tool::V2).base().join(" "),
            "docker compose -p site --project-directory /srv/site -f /srv/site/compose.yaml -f /srv/site/compose.prod.yaml --env-file /srv/site/.env"
        );
        assert!(project(Tool::V1).base().join(" ").starts_with("docker-compose -p site"));
        assert_eq!(up_args(&["web", "db"], true).join(" "), "up -d --no-deps web db");
        assert_eq!(up_args(&["web"], false).join(" "), "up --no-start --no-deps web");
        assert_eq!(absolute("docker-compose.yml", "/srv/site/"), "/srv/site/docker-compose.yml");
        assert_eq!(absolute("/a/b.yml", "/srv"), "/a/b.yml");
        assert!(valid_service("web_1.x-y"));
        assert!(!valid_service("-f"));
        assert!(!valid_service("a b"));
    }

    #[test]
    fn script() {
        let p = project(Tool::V2);
        let web = image(find_image(FILE, "web"));
        let db = image(find_image(FILE, "db"));
        let edits = [FileEdit {
            file: "/srv/site/compose.yaml",
            backup: "/srv/site/compose.yaml.20261212.bak",
            lines: vec![(&web, "nginx:1.27"), (&db, "postgres:17")],
        }];
        let s = Script {
            marker: "#rt-1",
            sudo: true,
            project: &p,
            images: &["nginx:1.27", "postgres:17"],
            edits: &edits,
            running: &["web"],
            stopped: &["db"],
        }
        .render();
        assert!(s.contains("D='sudo -n docker'\nS='sudo -n'\nimg='nginx:1.27 postgres:17'\n"));
        assert!(s.contains("compose() { $D compose '-p' 'site' '--project-directory' '/srv/site' '-f' '/srv/site/compose.yaml'"));
        assert!(s.contains("$D pull -- \"$i\""), "先用 docker pull 逐个拉取新镜像，可以取消");
        assert!(s.contains("e=$($S cp -p -- \"$f0\" \"$k0\" 2>&1) || fail_edit"));
        assert!(s.contains(
            "O5='    image: nginx:1.25   # 跟随上游' R5='    image: nginx:1.27   # 跟随上游' O13='    image: \"postgres:16\"' R13='    image: \"postgres:17\"' awk -v lines='5 13' '"
        ));
        assert!(s.contains("printf '%s' \"${new%.}\" | $S tee -- \"$f0\""), "不用临时文件，用 tee 写回保留属主和权限");
        assert!(s.contains("  compose 'up' '-d' '--no-deps' 'web' || return 1\n  compose 'up' '--no-start' '--no-deps' 'db' || return 1\n"));
        assert!(s.contains("for s in 'web'; do\n"), "只检查原来在运行的服务");
        assert!(s.contains("--filter 'label=com.docker.compose.oneoff=False' --filter \"label=com.docker.compose.service=$s\""));
        assert!(s.contains("e=$($S rm -f -- \"$k0\" 2>&1 >/dev/null)"));

        let s = Script {
            marker: "#rt-1",
            sudo: false,
            project: &project(Tool::V1),
            images: &["nginx:1.27"],
            edits: &edits[..],
            running: &[],
            stopped: &["web"],
        }
        .render();
        assert!(s.contains("S=''\n"));
        assert!(s.contains("compose() { $S docker-compose '-p'"));
        assert!(!s.contains("step check"), "原来没在运行时不检查");
    }
}
