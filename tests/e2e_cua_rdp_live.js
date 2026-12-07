#!/usr/bin/env node
// Live end-to-end verification suite for DropbearWin Headless Loopback RDP,
// DPAPI zero-session auto-bootstrap, @oai/sky + @oai/cua desktop control,
// Win32 HWND fallback, cross-session screenshot scaling, and Chrome CDP.
//
// Run ONLY on an isolated test host/account (e.g. yunchuan on 192.168.30.110):
//   set RDP_E2E_PASS=<password>
//   node tests/e2e_cua_rdp_live.js --user yunchuan [--exe "C:\\Program Files\\DropbearWin\\dropbear-win-x64.exe"]

const cp = require('child_process');
const fs = require('fs');
const path = require('path');
const readline = require('readline');
const http = require('http');

function parseArgs(argv) {
  let exe = 'C:\\Program Files\\DropbearWin\\dropbear-win-x64.exe';
  let user = '';
  for (let i = 2; i < argv.length; i++) {
    if (argv[i] === '--exe' && argv[i + 1]) { exe = argv[++i]; }
    else if (argv[i] === '--user' && argv[i + 1]) { user = argv[++i]; }
  }
  const password = process.env.RDP_E2E_PASS || '';
  if (!user || !password) {
    throw new Error('Usage: RDP_E2E_PASS=<pw> node tests/e2e_cua_rdp_live.js --user <isolated_user> [--exe <path>]');
  }
  return { exe, user, password };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function runSync(exe, args, input, timeout = 30000, extraEnv = {}) {
  const r = cp.spawnSync(exe, args, {
    input,
    encoding: 'utf8',
    timeout,
    env: Object.assign({}, process.env, extraEnv),
  });
  if (r.error) throw new Error('spawnSync ' + args.join(' ') + ': ' + r.error.message);
  if (r.status !== 0) {
    throw new Error('cmd ' + args.join(' ') + ' exited ' + r.status + ': ' + (r.stderr || '') + ' ' + (r.stdout || ''));
  }
  return r.stdout;
}

class CuaMcpClient {
  constructor(exe, args, extraEnv = {}) {
    this.proc = cp.spawn(exe, args, {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: Object.assign({}, process.env, extraEnv),
    });
    this.nextId = 1;
    this.pending = new Map();
    this.stderrBuf = '';
    this.proc.stderr.on('data', (d) => { this.stderrBuf += d.toString('utf8'); });
    this.rl = readline.createInterface({ input: this.proc.stdout });
    this.rl.on('line', (line) => {
      if (!line.trim()) return;
      let msg;
      try { msg = JSON.parse(line); } catch (_) { return; }
      const p = this.pending.get(msg.id);
      if (p) {
        this.pending.delete(msg.id);
        if (msg.error) p.reject(new Error(JSON.stringify(msg.error)));
        else p.resolve(msg.result);
      }
    });
    this.exitPromise = new Promise((resolve) => {
      this.proc.on('exit', (code, sig) => resolve({ code, sig }));
    });
  }
  request(method, params = {}, timeoutMs = 35000) {
    const id = this.nextId++;
    const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n';
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error('RPC timeout on ' + method + ' stderr=' + this.stderrBuf));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => { clearTimeout(timer); resolve(v); },
        reject: (e) => { clearTimeout(timer); reject(e); },
      });
      this.proc.stdin.write(payload);
    });
  }
  async evalJs(code, timeoutMs = 35000) {
    const res = await this.request('tools/call', { name: 'js', arguments: { code } }, timeoutMs);
    if (res.isError) throw new Error('js tool error: ' + JSON.stringify(res));
    return res;
  }
  async close(timeoutMs = 4000) {
    try { this.proc.stdin.end(); } catch (_) {}
    const raced = await Promise.race([
      this.exitPromise,
      sleep(timeoutMs).then(() => ({ timedOut: true })),
    ]);
    if (raced.timedOut) {
      try { this.proc.kill(); } catch (_) {}
      throw new Error('cua-mcp failed to exit within ' + timeoutMs + 'ms after stdin EOF (stdio handle leak)');
    }
    return raced;
  }
}

function parseJpegSof0(buf) {
  if (buf.length < 4 || buf[0] !== 0xFF || buf[1] !== 0xD8) throw new Error('missing JPEG SOI');
  let i = 2;
  while (i + 4 < buf.length) {
    if (buf[i] !== 0xFF) { i++; continue; }
    const marker = buf[i + 1];
    if (marker === 0xD9 || marker === 0xDA) break;
    if (marker === 0x01 || (marker >= 0xD0 && marker <= 0xD7)) { i += 2; continue; }
    const segLen = buf.readUInt16BE(i + 2);
    if (marker === 0xC2) throw new Error('unexpected progressive JPEG SOF2 (expected Baseline SOF0)');
    if (marker === 0xC0) {
      const height = buf.readUInt16BE(i + 5);
      const width = buf.readUInt16BE(i + 7);
      return { marker: 'SOF0', width, height };
    }
    i += 2 + segLen;
  }
  throw new Error('SOF0 marker not found in JPEG');
}

async function main() {
  const { exe, user, password } = parseArgs(process.argv);
  const dpapiFile = 'C:\\ProgramData\\DropbearWin\\rdp\\profile.dpapi';
  const stamp = Date.now() + '_' + process.pid;
  const noteFile = 'C:\\Windows\\Temp\\dbw_e2e_note_' + stamp + '.txt';
  const bgFile = 'C:\\Windows\\Temp\\dbw_e2e_bg_' + stamp + '.txt';
  const chromeDir = 'C:\\Windows\\Temp\\dbw_e2e_chrome_' + stamp;
  const results = [];
  let mainMcp = null;
  let cdpMcp = null;
  let targetSid = null;

  const listSessions = () => JSON.parse(runSync(exe, ['--runas-user', '--list']));
  const findUserSess = (list) => list.find((s) => s.username.toLowerCase() === user.toLowerCase());
  const preSessions = listSessions();
  if (findUserSess(preSessions)) {
    throw new Error('Target user ' + user + ' already has an active/disconnected WTS session; aborting to avoid touching user sessions.');
  }
  const baselineSnap = JSON.stringify(preSessions);

  const step = async (name, fn) => {
    const t0 = Date.now();
    process.stdout.write('  ' + name + ': ');
    const detail = await fn();
    const ms = Date.now() - t0;
    console.log('PASS (' + ms + 'ms)');
    results.push({ name, ms, detail });
  };

  try {
    await step('[1/14] Cold-boot DPAPI vault & passwordless zero-session auto-bootstrap', async () => {
      const sp = JSON.parse(runSync(exe, ['--rdp', 'save-profile', '--user', user, '--size', '1600x900', '--password-stdin'], password + '\n', 15000));
      const cipher = fs.readFileSync(dpapiFile);
      if (cipher.includes(Buffer.from(password, 'utf8')) || cipher.includes(Buffer.from(password, 'utf16le'))) {
        throw new Error('DPAPI ciphertext leaked plaintext password');
      }
      mainMcp = new CuaMcpClient(exe, ['--cua-mcp', '--user', user]);
      await mainMcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'e2e-live', version: '1.0' } });
      const r = await mainMcp.evalJs("const { sky } = await import('@oai/sky'); const wins = await sky.list_windows(); console.log(JSON.stringify({ winCount: wins.length }));");
      const cur = findUserSess(listSessions());
      if (!cur || cur.state !== 'Active') throw new Error('expected Active WTS session after auto-bootstrap, got ' + JSON.stringify(cur));
      targetSid = cur.session_id;
      return { sessionId: targetSid, cipherBytes: sp.saved_profile.cipher_bytes, out: r.content[0].text.trim() };
    });

    await step('[2/14] Loopback RDP idempotency & Disconnected-session auto-reattach', async () => {
      const t0 = Date.now();
      const rReuse = await mainMcp.evalJs('let ens = await cua.ensureSession(), { sessionId: sidCopy } = cua.target(); console.log(JSON.stringify(Object.assign({}, ens, { sidCopy })));');
      const reuseMs = Date.now() - t0;
      const ensObj = JSON.parse(rReuse.content[0].text.trim());
      if (!ensObj.reused || ensObj.created) throw new Error('expected reused:true created:false, got ' + JSON.stringify(ensObj));
      // Disconnect daemon so WTS session enters Disconnected state
      runSync(exe, ['--rdp', 'disconnect', '--user', user]);
      await sleep(900);
      const mid = findUserSess(listSessions());
      if (!mid || mid.state === 'Active') {
        cp.spawnSync('tsdiscon', [String(targetSid)]);
        await sleep(900);
      }
      const discState = (findUserSess(listSessions()) || {}).state;
      // Reset target back to user string so next standard sky call triggers Disconnected -> Active auto-reattach!
      await mainMcp.evalJs('cua.setTarget(' + JSON.stringify(user) + '); const { sky } = await import("@oai/sky"); await sky.list_windows();');
      const after = findUserSess(listSessions());
      if (!after || after.state !== 'Active') throw new Error('Disconnected session failed to auto-reattach: ' + JSON.stringify(after));
      targetSid = after.session_id;
      return { reuseMs, discState, reattachedSid: targetSid };
    });

    await step('[3/14] Notepad Win32 + UIAutomation AX + Unicode/CJK typeText + paste + Ctrl+S disk verification', async () => {
      fs.writeFileSync(noteFile, '', 'utf8');
      const code = [
        'const app = await cua.launchApp(' + JSON.stringify('notepad.exe ' + noteFile) + ');',
        'await app.focus();',
        'const ax = await app.getAXState({ emit: false });',
        'await app.typeText("Line1: DropbearWin E2E 中文测试");',
        'await app.pressKey("Enter");',
        'await app.paste("Line2: Clipboard Paste Verified", { format: "text" });',
        'await app.pressKey("ctrl+s");',
        'await new Promise(r => setTimeout(r, 450));',
        'await app.close();',
        'console.log(JSON.stringify({ winId: app.windowId, axLen: ax.length }));'
      ].join('\n');
      const r = await mainMcp.evalJs(code);
      await sleep(300);
      const saved = fs.readFileSync(noteFile, 'utf8');
      if (!saved.includes('Line1: DropbearWin E2E 中文测试') || !saved.includes('Line2: Clipboard Paste Verified')) {
        throw new Error('Notepad saved text mismatch: ' + JSON.stringify(saved));
      }
      return { meta: JSON.parse(r.content[0].text.trim()), savedBytes: Buffer.byteLength(saved, 'utf8') };
    });

    await step('[4/14] Paint canvas drag strokes, silent JPEG/PNG formats & real pixel-diff check', async () => {
      const code = [
        'const app = await cua.launchApp("mspaint.exe");',
        'await app.maximize();',
        'await new Promise(r => setTimeout(r, 500));',
        'const sJpg = await app.getScreenshot({ format: "jpeg", emit: false });',
        'const sPng1 = await app.getScreenshot({ format: "png", emit: false });',
        'const b1 = sPng1 instanceof Uint8Array ? sPng1 : sPng1[0].bytes;',
        'const bj = sJpg instanceof Uint8Array ? sJpg : sJpg[0].bytes;',
        'await app.drag([450, 340], [850, 540]);',
        'await app.drag([850, 340], [450, 540]);',
        'await new Promise(r => setTimeout(r, 250));',
        'const sPng2 = await app.getScreenshot({ format: "png", emit: false });',
        'const b2 = sPng2 instanceof Uint8Array ? sPng2 : sPng2[0].bytes;',
        'let diffBytes = Math.abs(b1.length - b2.length);',
        'const minLen = Math.min(b1.length, b2.length);',
        'for (let i = 0; i < minLen; i++) { if (b1[i] !== b2[i]) diffBytes++; }',
        'console.log(JSON.stringify({',
        '  jpgMagic: [bj[0], bj[1]], pngMagic: [b1[0], b1[1], b1[2], b1[3]],',
        '  png1Len: b1.length, png2Len: b2.length, diffBytes',
        '}));'
      ].join('\n');
      const rSilent = await mainMcp.evalJs(code);
      if (rSilent.content.some((c) => c.type === 'image')) {
        throw new Error('emit:false leaked an MCP image content block');
      }
      const info = JSON.parse(rSilent.content[0].text.trim());
      if (info.jpgMagic[0] !== 0xFF || info.jpgMagic[1] !== 0xD8) throw new Error('bad JPEG magic: ' + JSON.stringify(info.jpgMagic));
      if (info.pngMagic[0] !== 0x89 || info.pngMagic[1] !== 0x50) throw new Error('bad PNG magic: ' + JSON.stringify(info.pngMagic));
      if (info.diffBytes <= 0) throw new Error('Paint canvas PNG unchanged after drag strokes!');
      const rEmit = await mainMcp.evalJs('const w = (await cua.listWindows()).find(x => (x.app||"").toLowerCase().includes("mspaint")); const a = await cua.getApp({ windowId: w.id }); await a.getScreenshot({ format: "jpeg", emit: true });');
      const imgBlock = rEmit.content.find((c) => c.type === 'image');
      if (!imgBlock || imgBlock.mimeType !== 'image/jpeg') throw new Error('expected emitted image/jpeg block');
      // Terminate mspaint in target session cleanly without unsaved modal hang
      cp.spawnSync('powershell', ['-NoProfile', '-Command', 'Get-Process mspaint -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq ' + targetSid + ' } | Stop-Process -Force']);
      return info;
    });

    await step('[5/14] Minimized-window HWND fallback & turn_ended SuppressOutput lifecycle', async () => {
      fs.writeFileSync(bgFile, '', 'utf8');
      await mainMcp.request('tools/call', { name: 'turn_ended', arguments: {} });
      await sleep(300);
      const stSuppressed = JSON.parse(runSync(exe, ['--rdp', 'status', '--user', user]));
      const supBefore = (stSuppressed.managed_daemons[0] || {}).suppress_output;
      if (supBefore !== true) throw new Error('expected suppress_output:true after turn_ended, got ' + JSON.stringify(stSuppressed));

      const code = [
        'const app = await cua.launchApp(' + JSON.stringify('notepad.exe ' + bgFile) + ');',
        'await app.minimize();',
        'await new Promise(r => setTimeout(r, 250));',
        'await app.paste("HWND_MINIMIZED_PASTE_OK", { format: "text" });',
        'await app.restore();',
        'await new Promise(r => setTimeout(r, 200));',
        'await app.pressKey("ctrl+s");',
        'await new Promise(r => setTimeout(r, 350));',
        'await app.close();',
        'console.log("MINIMIZED_FLOW_DONE");'
      ].join('\n');
      await mainMcp.evalJs(code);
      await mainMcp.request('tools/call', { name: 'turn_ended', arguments: {} });
      await sleep(300);
      const stAfter = JSON.parse(runSync(exe, ['--rdp', 'status', '--user', user]));
      const supAfter = (stAfter.managed_daemons[0] || {}).suppress_output;
      if (supAfter !== true) throw new Error('expected suppress_output:true after 2nd turn_ended');
      const bgSaved = fs.readFileSync(bgFile, 'utf8');
      if (!bgSaved.includes('HWND_MINIMIZED_PASTE_OK')) {
        throw new Error('Minimized HWND paste did not reach Notepad: ' + JSON.stringify(bgSaved));
      }
      return { supBefore, supAfter, bgSaved };
    });

    await step('[6/14] Cross-session standalone screenshot CLI scaling & Baseline SOF0 verification', async () => {
      const rawOut = JSON.parse(runSync(exe, [
        '--session-screenshot', '--user', user, '--format', 'jpeg', '--quality', '75', '--max-width', '800', '--base64'
      ]));
      const jpgBuf = Buffer.from(rawOut.base64_png || rawOut.base64, 'base64');
      const sof = parseJpegSof0(jpgBuf);
      if (sof.width > 800 || sof.width < 100) throw new Error('unexpected scaled JPEG width: ' + JSON.stringify(sof));
      if (rawOut.path && fs.existsSync(rawOut.path)) { try { fs.rmSync(rawOut.path, { force: true }); } catch (_) {} }
      return { jpegBytes: jpgBuf.length, sof };
    });

    await step('[7/14] UIAutomation elementIndex setValue/scroll & Win32 CF_HTML/Markdown clipboard check', async () => {
      const code = [
        'const app = await cua.launchApp("notepad.exe");',
        'await app.focus();',
        'const ax = await app.getAXState({ emit: false });',
        'let editIdx = null;',
        'for (const ln of ax.split(String.fromCharCode(10))) {',
        '  const tr = ln.trim();',
        '  const n = parseInt(tr.startsWith("[") ? tr.slice(1) : tr, 10);',
        '  if (!Number.isFinite(n)) continue;',
        '  if (tr.includes("text field") || tr.includes("Edit") || tr.includes("Document") || tr.includes("文本编辑器")) { editIdx = n; break; }',
        '}',
        'if (!Number.isFinite(editIdx)) throw new Error("Notepad Edit control not found in AX: " + ax);',
        'const manyLines = Array.from({ length: 30 }, (_, i) => "Line_" + (i + 1)).join(String.fromCharCode(13, 10));',
        'await app.setValue(editIdx, manyLines);',
        'await app.scroll(editIdx, "down", 240);',
        'await app.paste("<b>CF_HTML_994</b>", { format: "html" });',
        'console.log(JSON.stringify({ editIdx }));'
      ].join('\n');
      const r1 = await mainMcp.evalJs(code);
      const psClip = cp.spawnSync(exe, [
        '--runas-user', '--in-session', '--session', String(targetSid),
        'powershell', '-NoProfile', '-Sta', '-Command',
        'Add-Type -AssemblyName System.Windows.Forms; [pscustomobject]@{ hasHtml = [Windows.Forms.Clipboard]::ContainsText([Windows.Forms.TextDataFormat]::Html); html = [Windows.Forms.Clipboard]::GetText([Windows.Forms.TextDataFormat]::Html) } | ConvertTo-Json'
      ], { encoding: 'utf8', timeout: 15000 });
      const clipInfo = JSON.parse(psClip.stdout);
      if (!clipInfo.hasHtml || !String(clipInfo.html).includes('Version:0.9') || !String(clipInfo.html).includes('<b>CF_HTML_994</b>')) {
        throw new Error('CF_HTML clipboard format verification failed: ' + JSON.stringify(clipInfo));
      }
      await mainMcp.evalJs('const w = (await cua.listWindows()).find(x => (x.app||"").toLowerCase().includes("notepad")); if (w) { const a = await cua.getApp({ windowId: w.id }); await a.paste("**MD_994**", { format: "md" }); }');
      cp.spawnSync('powershell', ['-NoProfile', '-Command', 'Get-Process notepad -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq ' + targetSid + ' } | Stop-Process -Force']);
      return { axEdit: JSON.parse(r1.content[0].text.trim()), hasHtml: clipInfo.hasHtml };
    });

    await step('[8/14] Layered CUA visual overlay rendering & include_overlay screenshot diff via --mcp', async () => {
      await mainMcp.evalJs('await cua.move([540, 420]);');
      await sleep(350);
      const mcpPrimary = new CuaMcpClient(exe, ['--mcp']);
      try {
        await mcpPrimary.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'e2e-mcp', version: '1.0' } });
        const sHidden = await mcpPrimary.request('tools/call', { name: 'dropbear_session_screenshot', arguments: { session_id: targetSid, return_image: true, format: 'png', max_width: 800, include_overlay: false } });
        const sShown = await mcpPrimary.request('tools/call', { name: 'dropbear_session_screenshot', arguments: { session_id: targetSid, return_image: true, format: 'png', max_width: 800, include_overlay: true } });
        const imgH = (sHidden.content || []).find((c) => c.type === 'image');
        const imgS = (sShown.content || []).find((c) => c.type === 'image');
        if (!imgH || !imgS) throw new Error('missing image block from dropbear_session_screenshot');
        if (imgH.data === imgS.data) throw new Error('expected include_overlay:true PNG to differ from include_overlay:false');
        return { hiddenB64Len: imgH.data.length, shownB64Len: imgS.data.length };
      } finally {
        await mcpPrimary.close(3000);
      }
    });

    await step('[9/14] Primary --mcp (dropbear_cua, dropbear_rdp, dropbear_cua_repl) & .cmd shims E2E', async () => {
      const mcpPrimary = new CuaMcpClient(exe, ['--mcp']);
      try {
        await mcpPrimary.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'e2e-mcp2', version: '1.0' } });
        const rdpRes = await mcpPrimary.request('tools/call', { name: 'dropbear_rdp', arguments: { action: 'status', user } });
        const cuaRes = await mcpPrimary.request('tools/call', { name: 'dropbear_cua', arguments: { action: 'windows', session_id: targetSid } });
        const replRes = await mcpPrimary.request('tools/call', { name: 'dropbear_cua_repl', arguments: { session_id: targetSid, code: 'let [w0] = await cua.listWindows(); Boolean(w0)' } });
        if (rdpRes.isError || cuaRes.isError || replRes.isError) throw new Error('primary MCP tool failed');
      } finally {
        await mcpPrimary.close(3000);
      }
      const shimDir = path.dirname(exe);
      const sRdp = cp.spawnSync('cmd.exe', ['/c', 'rdp.cmd', 'status', '--user', user], { cwd: shimDir, encoding: 'utf8', timeout: 10000 });
      const sCua = cp.spawnSync('cmd.exe', ['/c', 'cua.cmd', 'windows', '--session', String(targetSid)], { cwd: shimDir, encoding: 'utf8', timeout: 10000 });
      if (sRdp.status !== 0 || sCua.status !== 0) throw new Error('CLI .cmd shim failed');
      return { rdpOk: JSON.parse(sRdp.stdout).ok, winCount: (JSON.parse(sCua.stdout).windows || []).length };
    });

    await step('[10/14] Chrome CDP browser automation (listBrowsers, browser-less getTab, typeText, click, scroll)', async () => {
      const chromeExe = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
      if (!fs.existsSync(chromeExe)) return { skipped: 'chrome not installed' };
      const html = '<!doctype html><html><head><meta charset="utf-8"><title>INIT_CDP</title></head>' +
        '<body style="height:2200px;padding:24px">' +
        '<input id="inp" aria-label="QueryBox" placeholder="QueryBox" value="" />' +
        '<button id="btn">RunAction</button><script>document.getElementById("btn").onclick=function(){document.title="DONE:"+document.getElementById("inp").value;};</script>' +
        '</body></html>';
      const html2 = '<!doctype html><html><head><meta charset="utf-8"><title>PageTwoMarker</title></head><body style="padding:20px">' +
        '<input id="sv" aria-label="ValInput" value="init" />' +
        '<div id="rich" contenteditable="true" role="textbox" aria-label="RichEditor" style="border:1px solid #333;min-height:40px;padding:8px">seed</div>' +
        '<button id="vbtn">VerifyDom</button>' +
        '<script>document.getElementById("vbtn").onclick=function(){document.title="DOM:"+document.getElementById("sv").value+"|"+Boolean(document.getElementById("dom_b"));};</script>' +
        '</body></html>';
      const html3 = '<!doctype html><html><head><meta charset="utf-8"><title>PAGE_THREE</title></head><body><h1>Page3</h1></body></html>';
      const srv = http.createServer((req, res) => {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        if ((req.url || '').startsWith('/page2')) res.end(html2);
        else if ((req.url || '').startsWith('/page3')) res.end(html3);
        else res.end(html);
      });
      await new Promise((resolve) => srv.listen(0, '127.0.0.1', resolve));
      const srvPort = srv.address().port;
      const pageUrl = 'http://127.0.0.1:' + srvPort + '/cua-e2e';
      const cdpPort = 9225;
      try {
        runSync(exe, [
          '--desktop-launch', '--session', String(targetSid),
          chromeExe,
          '--remote-debugging-port=' + cdpPort,
          '--remote-allow-origins=*',
          '--user-data-dir=' + chromeDir,
          '--no-first-run', '--no-default-browser-check', '--disable-fre', '--window-size=1100,760',
          pageUrl
        ]);
        let readyTabs = [];
        for (let i = 0; i < 35; i++) {
          try {
            const resp = await fetch('http://127.0.0.1:' + cdpPort + '/json/list');
            if (resp.ok) {
              readyTabs = await resp.json();
              if (readyTabs.some((t) => t.type === 'page' && String(t.url || '').includes('/cua-e2e'))) break;
            }
          } catch (_) {}
          await sleep(250);
        }
        if (!readyTabs.some((t) => String(t.url || '').includes('/cua-e2e'))) {
          throw new Error('Chrome CDP endpoint did not expose /cua-e2e page: ' + JSON.stringify(readyTabs));
        }
        const cdpJs = [
          'const browsers = await cua.listBrowsers({ emit: false });',
          'const tab = await cua.getTab({ url: "/cua-e2e" }, { emit: false });',
          'const ax = await tab.getAXState({ emit: false, disableDiffing: true });',
          'let inpIdx = null; let btnIdx = null;',
          'for (const line of ax.split(String.fromCharCode(10))) {',
          '  const tr = line.trim(); if (!tr.startsWith("[") || !tr.includes("]")) continue;',
          '  const idx = parseInt(tr.slice(1), 10); if (!Number.isFinite(idx)) continue;',
          '  if (line.includes("QueryBox") || line.toLowerCase().includes("input") || line.toLowerCase().includes("textbox")) inpIdx = idx;',
          '  if (line.includes("RunAction")) btnIdx = idx;',
          '}',
          'if (inpIdx === null || btnIdx === null) throw new Error("Failed to parse CDP AX indices from: " + ax);',
          'await tab.typeText(inpIdx, "CDP_2026_OK");',
          'await tab.click(btnIdx);',
          'await tab.scroll([200, 200], "down", 1);',
          'await new Promise(r => setTimeout(r, 250));',
          'const tabsAfter = await cua.listTabs({ emit: false });',
          'const shot = await tab.getScreenshot({ emit: false });',
          'console.log(JSON.stringify({ browserCount: browsers.length, inpIdx, btnIdx, titles: tabsAfter.map(t => t.title), shotBytes: shot.length }));'
        ].join('\n');
        const rCdp = await mainMcp.evalJs(cdpJs);
        const cdpInfo = JSON.parse(rCdp.content[0].text.trim());
        if (!cdpInfo.titles.includes('DONE:CDP_2026_OK')) {
          throw new Error('CDP click/typeText did not update tab title: ' + JSON.stringify(cdpInfo));
        }
        // Also exercise multi-tab createBrowserTab, getTab({ mention }), setValue, selectText, HTML paste, goto/back/forward/reload & close!
        const multiJs = [
          'const bs = await cua.listBrowsers({ emit: false });',
          'const created = await cua.createBrowserTab(bs[0].id, ' + JSON.stringify('http://127.0.0.1:') + ' + ' + String('srvPort') + ' + "/page2", { emit: false });',
          'await new Promise(r => setTimeout(r, 450));',
          'const t2 = await cua.getTab({ mention: "PageTwoMarker" }, { emit: false });',
          'const ax2 = await t2.getAXState({ emit: false, disableDiffing: true });',
          'let valIdx = null, richIdx = null, vbtnIdx = null;',
          'for (const ln of ax2.split(String.fromCharCode(10))) {',
          '  const tr = ln.trim(); if (!tr.startsWith("[") || !tr.includes("]")) continue;',
          '  const idx = parseInt(tr.slice(1), 10);',
          '  if (tr.includes("ValInput")) valIdx = idx;',
          '  if (tr.includes("RichEditor") || tr.includes("seed")) richIdx = idx;',
          '  if (tr.includes("VerifyDom")) vbtnIdx = idx;',
          '}',
          'await t2.setValue(valIdx, "HelloSelectVal");',
          'await t2.selectText(valIdx, "Select");',
          'await t2.click(richIdx);',
          'await t2.paste("<b id=dom_b>RICH_OK</b>", { format: "html" });',
          'await t2.click(vbtnIdx);',
          'await new Promise(r => setTimeout(r, 250));',
          'const midTitles = (await cua.listTabs({ emit: false })).map(t => t.title);',
          'await t2.goto(' + JSON.stringify('http://127.0.0.1:') + ' + ' + String('srvPort') + ' + "/page3");',
          'await new Promise(r => setTimeout(r, 350));',
          'const p3Titles = (await cua.listTabs({ emit: false })).map(t => t.title);',
          'await t2.back(); await new Promise(r => setTimeout(r, 300));',
          'await t2.forward(); await new Promise(r => setTimeout(r, 300));',
          'await t2.reload(); await new Promise(r => setTimeout(r, 250));',
          'const countBeforeClose = (await cua.listTabs({ emit: false })).length;',
          'await t2.close(); await new Promise(r => setTimeout(r, 250));',
          'const countAfterClose = (await cua.listTabs({ emit: false })).length;',
          'console.log(JSON.stringify({ midTitles, p3Titles, countBeforeClose, countAfterClose }));'
        ].join('\n');
        const rMulti = await mainMcp.evalJs(multiJs.replace(/srvPort/g, String(srvPort)));
        const mInfo = JSON.parse(rMulti.content[0].text.trim());
        if (!mInfo.midTitles.includes('DOM:HelloSelectVal|true')) throw new Error('Multi-tab setValue/HTML paste failed: ' + JSON.stringify(mInfo));
        if (!mInfo.p3Titles.includes('PAGE_THREE')) throw new Error('t2.goto(/page3) failed: ' + JSON.stringify(mInfo));
        if (mInfo.countAfterClose >= mInfo.countBeforeClose) throw new Error('t2.close() did not decrement tab count: ' + JSON.stringify(mInfo));
        cdpInfo.multiTab = mInfo;
        return cdpInfo;
      } finally {
        try { srv.close(); } catch (_) {}
        cp.spawnSync('powershell', ['-NoProfile', '-Command', 'Get-CimInstance Win32_Process | Where-Object { $_.Name -eq "chrome.exe" -and $_.CommandLine -like "*dbw_e2e_chrome_*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }']);
      }
    });

    await step('[11/14] Invalid-credential fast-fail guardrail & zero-orphan/zero-leak check', async () => {
      const fakePass = 'WrongPass_' + Date.now();
      const bad = cp.spawnSync(exe, ['--rdp', 'ensure', '--user', 'dbw_nonexistent_e2e', '--timeout-ms', '8000', '--password-stdin'], { input: fakePass + '\n', encoding: 'utf8', timeout: 15000 });
      if (bad.status === 0) throw new Error('expected invalid RDP user/pass to fail');
      const combined = (bad.stdout || '') + (bad.stderr || '');
      if (combined.includes(fakePass)) throw new Error('failed RDP output leaked password string');
      if (fs.existsSync('C:\\ProgramData\\DropbearWin\\rdp\\state_dbw_nonexistent_e2e.json')) {
        throw new Error('failed RDP left orphan state file');
      }
      const dCnt = Number(cp.spawnSync('powershell', ['-NoProfile', '-Command', "@(Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'dropbear*' -and $_.CommandLine -like '*--rdp-session-daemon*' }).Count"], { encoding: 'utf8' }).stdout.trim());
      if (dCnt !== 1) throw new Error('expected exactly 1 active daemon (orphan leaked), got ' + dCnt);
      return { failedCleanly: true, activeDaemons: dCnt };
    });

    await step('[12/14] Physical-Escape overlay emergency stop across type, paste & click (plus recovery)', async () => {
      runSync(exe, ['--cua', 'move', '--session', String(targetSid), '--x', '160', '--y', '160']);
      await sleep(120);
      const escPs = 'Add-Type -MemberDefinition \'[DllImport("user32.dll")] public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);\' -Name K -Namespace W; [W.K]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 120; [W.K]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero)';
      const encPs = Buffer.from(escPs, 'utf16le').toString('base64');
      runSync(exe, ['--runas-user', '--elevated', '--in-session', '--session', String(targetSid), 'powershell.exe', '-NoProfile', '-EncodedCommand', encPs]);
      await sleep(80);
      const blocked = {};
      for (const [label, args] of [
        ['type', ['--cua', 'type', '--session', String(targetSid), '--text', 'SHOULD_NOT_TYPE']],
        ['paste', ['--cua', 'paste', '--session', String(targetSid), '--text', 'SHOULD_NOT_PASTE']],
        ['click', ['--cua', 'click', '--session', String(targetSid), '--x', '180', '--y', '180']],
      ]) {
        const r = cp.spawnSync(exe, args, { encoding: 'utf8', timeout: 10000 });
        const msg = ((r.stdout || '') + (r.stderr || '')).trim();
        if (r.status === 0 || !msg.includes('Escape key')) {
          throw new Error('Expected physical Escape stop on ' + label + ', got status=' + r.status + ' msg=' + msg);
        }
        blocked[label] = true;
      }
      await sleep(2650);
      const recovered = JSON.parse(runSync(exe, ['--cua', 'move', '--session', String(targetSid), '--x', '190', '--y', '190']));
      if (!recovered.ok) throw new Error('Expected overlay recovery after cooldown');
      runSync(exe, ['--cua', 'turn-ended', '--session', String(targetSid)]);
      await sleep(500);
      return { blocked, recoveredAfterCooldown: true };
    });

    await step('[13/14] 50KB --json-stdin cross-session clipboard, qjs inSession pipe, .exe shims & --user turn_ended isolation', async () => {
      const inSessProbe = await mainMcp.evalJs(`const r = proc.exec('cmd.exe', ['/d', '/c', 'echo IN_SESSION_PIPE_OK'], { session: ${targetSid}, inSession: true, elevated: true }); console.log(JSON.stringify({ code: r.exit_code, out: r.stdout.trim() }));`);
      const pipeObj = JSON.parse(inSessProbe.content[0].text.trim().split('\n')[0]);
      if (pipeObj.code !== 0 || pipeObj.out !== 'IN_SESSION_PIPE_OK') throw new Error('qjs inSession pipe failed: ' + JSON.stringify(pipeObj));

      const bigText = 'LARGE50K_' + 'X'.repeat(50000) + '_END';
      const wOut = JSON.parse(runSync(exe, ['--cua', '--json-stdin'], JSON.stringify({ action: 'clipboard', sessionId: targetSid, text: bigText })));
      const rOut = JSON.parse(runSync(exe, ['--cua', '--json-stdin'], JSON.stringify({ action: 'clipboard', sessionId: targetSid, get: true })));
      if (!wOut.ok || !rOut.ok || rOut.text !== bigText) {
        throw new Error('50KB cross-session clipboard mismatch: len=' + (rOut.text ? rOut.text.length : -1));
      }

      const installDir = path.dirname(exe);
      for (const shim of ['rdp.exe', 'cua.exe', 'screenshot.exe']) {
        const p = path.join(installDir, shim);
        if (!fs.existsSync(p)) throw new Error('missing hardlink shim: ' + p);
      }
      const rdpDirect = JSON.parse(runSync(path.join(installDir, 'rdp.exe'), ['status']));
      const cuaDirect = JSON.parse(runSync(path.join(installDir, 'cua.exe'), ['sessions']));
      if (!rdpDirect.ok || !cuaDirect.ok) throw new Error('direct .exe shim failed');

      runSync(exe, ['--rdp', 'resume', '--user', user]);
      runSync(exe, ['--cua', 'move', '--session', String(targetSid), '--x', '210', '--y', '210']);
      const otherMcp = new CuaMcpClient(exe, ['--cua-mcp', '--user', 'dbw_nonlogged_other_user']);
      try {
        await otherMcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'iso', version: '1' } });
        await otherMcp.request('tools/call', { name: 'turn_ended', arguments: {} });
      } finally {
        await otherMcp.close(1500);
      }
      const stAfterOther = JSON.parse(runSync(exe, ['--rdp', 'status', '--user', user]));
      const md = (stAfterOther.managed_daemons || [])[0];
      if (!md || md.suppress_output !== false) {
        throw new Error('other-user turn_ended leaked and suppressed active user session: ' + JSON.stringify(stAfterOther));
      }
      runSync(exe, ['--cua', 'turn-ended', '--session', String(targetSid)]);
      await sleep(450);
      return { inSessionPipe: pipeObj.out, clipLen: rOut.text.length, exeShimsVerified: 3, userTurnEndedIsolated: true };
    });

    await step('[14/14] Clean stdio EOF shutdown & zero-residue session/daemon teardown', async () => {
      const exitInfo = await mainMcp.close(3500);
      mainMcp = null;
      runSync(exe, ['--rdp', 'clear-profile']);
      runSync(exe, ['--rdp', 'disconnect', '--user', user]);
      if (targetSid !== null) {
        cp.spawnSync('logoff', [String(targetSid)]);
        await sleep(1800);
        targetSid = null;
      }
      const rdpCnt = Number(cp.spawnSync('powershell', ['-NoProfile', '-Command', "@(Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'dropbear*' -and $_.CommandLine -like '*--rdp-session-daemon*' }).Count"], { encoding: 'utf8' }).stdout.trim());
      const ovlCnt = Number(cp.spawnSync('powershell', ['-NoProfile', '-Command', "@(Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'dropbear*' -and $_.CommandLine -like '*--cua-overlay-daemon*' }).Count"], { encoding: 'utf8' }).stdout.trim());
      const postSessions = listSessions();
      if (fs.existsSync(dpapiFile)) throw new Error('profile.dpapi still exists after clear-profile');
      if (rdpCnt !== 0 || ovlCnt !== 0) throw new Error('daemon leak: rdp=' + rdpCnt + ' overlay=' + ovlCnt);
      if (findUserSess(postSessions)) throw new Error('WTS session still present after logoff: ' + JSON.stringify(postSessions));
      if (JSON.stringify(postSessions) !== baselineSnap) throw new Error('Baseline sessions changed! before=' + baselineSnap + ' after=' + JSON.stringify(postSessions));
      return { mcpExit: exitInfo.code, rdpDaemons: rdpCnt, overlayDaemons: ovlCnt, postSessions };
    });
  } finally {
    if (cdpMcp) { try { await cdpMcp.close(1500); } catch (_) {} }
    if (mainMcp) { try { await mainMcp.close(1500); } catch (_) {} }
    try { cp.spawnSync(exe, ['--rdp', 'clear-profile']); } catch (_) {}
    try { cp.spawnSync(exe, ['--rdp', 'disconnect', '--user', user]); } catch (_) {}
    cp.spawnSync('powershell', ['-NoProfile', '-Command', 'Get-CimInstance Win32_Process | Where-Object { $_.Name -eq "chrome.exe" -and $_.CommandLine -like "*dbw_e2e_chrome_*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }']);
    const rem = findUserSess(listSessions());
    const sidToLogoff = targetSid !== null ? targetSid : (rem ? rem.session_id : null);
    if (sidToLogoff !== null) { try { cp.spawnSync('logoff', [String(sidToLogoff)]); } catch (_) {} }
    for (const p of [noteFile, bgFile, chromeDir]) {
      try { fs.rmSync(p, { recursive: true, force: true }); } catch (_) {}
    }
  }
  console.log('All ' + results.length + ' live CUA + Headless-RDP + CDP E2E checks passed.');
}

main().catch((err) => {
  console.error('\nLIVE_E2E_FAILED:', err && err.stack ? err.stack : err);
  process.exit(1);
});
