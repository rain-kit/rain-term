import type { ArchiveFormat } from "./types";

/** 压缩时加在文件名后面的扩展名，不带点；与后端 archive.rs 的 Format::ext 一致。 */
export const FORMAT_EXT: Record<ArchiveFormat, string> = {
  tar: "tar",
  tarGz: "tar.gz",
  tarBz2: "tar.bz2",
  tarXz: "tar.xz",
  tarZst: "tar.zst",
  zip: "zip",
  gz: "gz",
  bz2: "bz2",
  xz: "xz",
  zst: "zst",
};

/** 能压缩成的格式，按界面上的顺序；与后端的 COMPRESS_FORMATS 一致。 */
export const COMPRESS_FORMATS: ArchiveFormat[] = ["tarGz", "zip", "tarXz", "tarZst", "tarBz2", "tar"];

/** 按后缀识别压缩包，长的在前；与后端的 SUFFIXES 一致。 */
const SUFFIXES: [string, ArchiveFormat][] = [
  [".tar.gz", "tarGz"],
  [".tgz", "tarGz"],
  [".tar.bz2", "tarBz2"],
  [".tbz2", "tarBz2"],
  [".tbz", "tarBz2"],
  [".tar.xz", "tarXz"],
  [".txz", "tarXz"],
  [".tar.zst", "tarZst"],
  [".tzst", "tarZst"],
  [".tar", "tar"],
  [".zip", "zip"],
  [".gz", "gz"],
  [".bz2", "bz2"],
  [".xz", "xz"],
  [".zst", "zst"],
];

/** 按文件名识别压缩包，返回格式和去掉后缀后的名字；只有后缀的名字（如 .gz）不算。 */
export function detectArchive(name: string): { format: ArchiveFormat; stem: string } | null {
  const n = name.toLowerCase();
  const hit = SUFFIXES.find(([s]) => n.length > s.length && n.endsWith(s));
  return hit ? { format: hit[1], stem: name.slice(0, name.length - hit[0].length) } : null;
}

/** 只压缩单个文件的格式，解压出的是一个文件而不是目录。 */
export const isSingleFile = (f: ArchiveFormat) => f === "gz" || f === "bz2" || f === "xz" || f === "zst";

/** 命令在各包管理器里的包名，没列出的和命令同名。 */
const PACKAGES: Record<string, Record<string, string>> = {
  "apt-get": { xz: "xz-utils" },
};

/** 用服务器的包管理器安装这些命令的命令行；installer 是后端检查出的包管理器，root 为 true 时不加 sudo。 */
export function installCommand(installer: string, root: boolean, commands: string[]) {
  const pkgs = commands.map((c) => PACKAGES[installer]?.[c] ?? c).join(" ");
  const s = root ? "" : "sudo ";
  switch (installer) {
    case "apt-get":
      return `${s}apt-get update && ${s}apt-get install -y ${pkgs}`;
    case "apk":
      return `${s}apk add ${pkgs}`;
    case "pacman":
      return `${s}pacman -S --noconfirm ${pkgs}`;
    default:
      return `${s}${installer} install -y ${pkgs}`;
  }
}

/** 把输入的路径转成绝对路径：相对路径按 base 解析，去掉 .、.. 和多余的 /；为空时返回 null。 */
export function resolvePath(base: string, input: string): string | null {
  const s = input.trim();
  if (!s) return null;
  const parts: string[] = [];
  for (const seg of (s.startsWith("/") ? s : `${base}/${s}`).split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") parts.pop();
    else parts.push(seg);
  }
  return `/${parts.join("/")}`;
}

/** path 就是 dir 或在 dir 里面；两者都是 resolvePath 处理过的绝对路径。 */
export const isWithin = (path: string, dir: string) => dir === "/" || path === dir || path.startsWith(`${dir}/`);
