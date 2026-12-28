// 隔離データで Skilvella（debug 版）を起動し、headless Chrome の CDP で検索し、MCP で読み込むまで通す。
// 使い方（リポジトリ直下）: bun --no-env-file .claude/skills/run-skilvella/driver.mjs [出力先フォルダー]
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const EXE = path.join(REPO, "target/debug/skilvella.exe");
const CHROME = process.env.CHROME_PATH ?? path.join(process.env.ProgramFiles, "Google/Chrome/Application/chrome.exe");
const outDir = path.resolve(process.argv[2] ?? path.join(os.tmpdir(), "run-skilvella"));
fs.mkdirSync(outDir, { recursive: true });
const work = fs.mkdtempSync(path.join(outDir, "work-"));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, fn, ms = 30000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`時間切れ: ${what}`);
    await sleep(200);
  }
}

// 架空のホームとスキル1件。USERPROFILE / APPDATA / CODEX_HOME を全部ここへ向ける
const home = path.join(work, "home");
const skillDir = path.join(home, ".agents/skills/paper-crane");
fs.mkdirSync(skillDir, { recursive: true });
fs.writeFileSync(path.join(skillDir, "SKILL.md"),
  "---\nname: paper-crane\ndescription: 折り紙の鶴を折る手順（架空の確認用スキル）\n---\n\n# 鶴\n\n正方形の紙を対角線で折る。\n");
const env = { ...process.env, USERPROFILE: home, APPDATA: path.join(home, "AppData/Roaming"),
  LOCALAPPDATA: path.join(home, "AppData/Local"), CODEX_HOME: path.join(home, ".codex"),
  SKILVELLA_MIGRATION_TEST_ROOT: work };

let app, chrome, ws;
try {
  // --no-tray と --no-autostart を両方渡す（引数なしだと本人の環境へ自動起動を登録する）
  app = spawn(EXE, ["--data-dir", path.join(work, "data"), "--port", "0", "--no-tray", "--no-autostart"], { env, cwd: work });
  let out = "";
  app.stdout.on("data", (d) => (out += d));
  app.stderr.on("data", (d) => (out += d));
  const base = await until("サーバー起動", () => {
    if (app.exitCode !== null) throw new Error(`起動失敗:\n${out}`);
    return out.match(/Browser:\s*(\S+)/)?.[1];
  });
  console.log(`起動: PID ${app.pid} ${base}`);

  const profile = path.join(work, "chrome-profile");
  fs.mkdirSync(profile);
  // Windows アカウントのロック防止: 起動前に Local State を書く（省かない）
  fs.writeFileSync(path.join(profile, "Local State"), JSON.stringify({
    password_manager: { os_password_blank: false, os_password_last_changed: "9223372036854775000" },
  }));
  chrome = spawn(CHROME, ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
    "--no-first-run", "--window-size=1280,800", "about:blank"], { stdio: "ignore" });
  const portFile = path.join(profile, "DevToolsActivePort");
  const port = await until("Chrome", () => fs.existsSync(portFile) && fs.readFileSync(portFile, "utf8").split("\n")[0]);
  const target = await until("ページ", async () =>
    (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === "page"));
  ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((ok, ng) => { ws.onopen = ok; ws.onerror = ng; });
  let seq = 0;
  const pending = new Map();
  const errors = [];
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id) pending.get(m.id)(m);
    else if (m.method === "Runtime.exceptionThrown") errors.push(m.params.exceptionDetails.text);
  };
  const cdp = (method, params = {}) => new Promise((ok, ng) => {
    pending.set(++seq, (m) => (m.error ? ng(new Error(m.error.message)) : ok(m.result)));
    ws.send(JSON.stringify({ id: seq, method, params }));
  });
  const js = async (expression) => (await cdp("Runtime.evaluate", { expression, returnByValue: true })).result.value;
  await cdp("Runtime.enable");
  await cdp("Page.enable");

  await cdp("Page.navigate", { url: base });
  await until("一覧", () => js(`document.body?.innerText.includes("paper-crane")`));
  // 代表操作: 本文の語で検索して送信する
  await js(`document.querySelector("#q").value="対角線"; document.querySelector("#search-form").requestSubmit()`);
  await until("検索結果", () => js(`location.search.includes("q=") && document.readyState==="complete"
    && !!document.querySelector(".skill-name")`));
  console.log(`画面の検索結果: ${await js(`[...document.querySelectorAll(".skill-name")].map(a=>a.textContent).join(",")`)}`);
  const png = path.join(outDir, "skilvella.png");
  fs.writeFileSync(png, Buffer.from((await cdp("Page.captureScreenshot")).data, "base64"));
  console.log(`撮影: ${png}`);
  if (errors.length) throw new Error(`画面の例外: ${errors.join(" / ")}`);

  // MCP（Streamable HTTP）: initialize -> search_skills -> load_skill
  let session, id = 0;
  const rpc = async (method, params, notify = false) => {
    const res = await fetch(new URL("mcp", base), {
      method: "POST",
      headers: { "content-type": "application/json", accept: "application/json, text/event-stream",
        ...(session ? { "mcp-session-id": session } : {}) },
      body: JSON.stringify({ jsonrpc: "2.0", ...(notify ? {} : { id: ++id }), method, params }),
    });
    session ??= res.headers.get("mcp-session-id");
    if (!res.ok) throw new Error(`MCP ${method}: HTTP ${res.status} ${await res.text()}`);
    if (notify) return;
    const text = await res.text();
    const json = text.trimStart().startsWith("{") ? text
      : text.split("\n").filter((l) => l.startsWith("data:") && l.includes('"jsonrpc"')).at(-1).slice(5);
    const msg = JSON.parse(json);
    if (msg.error || msg.result?.isError) throw new Error(`MCP ${method}: ${JSON.stringify(msg)}`);
    return msg.result;
  };
  await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "driver", version: "1" } });
  await rpc("notifications/initialized", {}, true);
  console.log(`MCP tools: ${(await rpc("tools/list", {})).tools.map((t) => t.name).join(", ")}`);
  const found = await rpc("tools/call", { name: "search_skills", arguments: { query: "折り紙" } });
  console.log(`search_skills: ${found.content[0].text.slice(0, 200)}`);
  const loaded = await rpc("tools/call", { name: "load_skill", arguments: { id: "paper-crane" } });
  const body = JSON.stringify(loaded);
  if (!body.includes("対角線")) throw new Error(`load_skill の本文がない: ${body.slice(0, 300)}`);
  console.log("load_skill: 本文を読み込めた\nOK");
} finally {
  ws?.close();
  for (const p of [chrome, app]) {
    if (p && p.exitCode === null) { p.kill(); await new Promise((r) => p.once("exit", r)); }
  }
  await sleep(500);
  fs.rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
}
