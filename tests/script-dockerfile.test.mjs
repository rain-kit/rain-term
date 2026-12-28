import assert from "node:assert/strict";
import test from "node:test";
import { runnerImport } from "vite";

const { module: { parseScript, scriptArgs, scriptCommand } } = await runnerImport("./src/lib/script.ts", { configFile: false });
const { module: { parseBuildArgs } } = await runnerImport("./src/lib/dockerfile.ts", { configFile: false });
const params = (text) => parseScript(text, "run.sh").params;

test("动态默认值不预填；仅修改 $2 时，$1 留空而非传入表达式", () => {
  for (const word of ["$HOME", "${HOME}/cache", "${HOME:-${TMPDIR}}/cache", '"$PWD"', "$(pwd)", "`pwd`", "$((1+2))", "~/cache", "a\\ b"]) {
    const list = params("dir=${1:-" + word + "}\nmode=$2");
    assert.deepEqual(list.map((p) => p.name), ["dir", "mode"]);
    assert.equal(list[0].dynamicDefault, "empty");
    const values = list.map((p) => p.value ?? "");
    assert.deepEqual(scriptArgs(list, values), []);
    values[1] = "debug";
    const args = scriptArgs(list, values);
    assert.equal(scriptCommand({ path: "run.sh", dir: "", interpreter: "bash", sudo: false, args, extra: "" }), "bash run.sh '' debug");
  }
});

test("区分仅省略时生效的默认值、固定值和手动填写的值", () => {
  const list = params('dir="${1-${HOME}/cache}"\nlabel=${2:-"a b"}\nmode=${3:-prod}');
  assert.equal(list[0].dynamicDefault, "unset");
  assert.deepEqual(list.map((p) => p.value), [undefined, "a b", "prod"]);
  assert.deepEqual(scriptArgs(list, ["/work", "a b", "prod"]), ["/work"]);
  assert.deepEqual(scriptArgs(list, ["/work", "a b", "test"]), ["/work", "a b", "test"]);
});

test("here-string 不吞参数；带引号的 here-document 不解析正文", () => {
  const list = params(`read v <<< "$1"\necho $2\ncat <<'EOF'\necho $9\nEOF\nmode=\${3:-debug}`);
  assert.deepEqual(list.map((p) => p.index), [1, 2, 3]);
  assert.equal(list[2].value, "debug");
  assert.equal(params('read v <<< "$1"\necho $2').length, 2);
  assert.equal(params('read v <<< "$1"').length, 1);
});

test("Dockerfile 的内嵌正文不声明 ARG，正文末尾的续行符不吞结束符", () => {
  for (const line of ["COPY <<EOF /data.txt", "RUN <<'EOF'", 'RUN cat <<"EOF"', "COPY \\\n <<EOF /data.txt"]) {
    const text = `FROM busybox\n${line}\nARG example=42\n# ignored\ntext\\\nEOF\nARG real=1`;
    assert.deepEqual(parseBuildArgs(text), [{ name: "real", value: "1" }]);
  }
});

test("多个内嵌文件、引号内的 <<、制表符、普通 ARG 续行", () => {
  const text = [
    "# escape=`", "COPY <<A <<-'B' /out/", "ARG one", "A", "ARG two", "\tB",
    'RUN echo "<<literal"', "ARG real=1 `", "# comment", '  label="a b"',
  ].join("\r\n");
  assert.deepEqual(parseBuildArgs(text), [{ name: "real", value: "1" }, { name: "label", value: "a b" }]);
});
