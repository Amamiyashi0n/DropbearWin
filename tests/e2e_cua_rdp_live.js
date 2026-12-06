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
    await step('[1/8] Cold-boot DPAPI vault & passwordless zero-session auto-bootstrap', async () => {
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

    await step('[2/8] Loopback RDP idempotency & Disconnected-session auto-reattach', async () => {
      const t0 = Date.now();
      const rReuse = await mainMcp.evalJs('const ens = await cua.ensureSession(); console.log(JSON.stringify(ens));');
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

    await step('[3/8] Notepad Win32 + UIAutomation AX + Unicode/CJK typeText + paste + Ctrl+S disk verification', async () => {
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

    await step('[4/8] Paint canvas drag strokes, silent JPEG/PNG formats & real pixel-diff check', async () => {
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

    await step('[5/8] Minimized-window HWND fallback & turn_ended SuppressOutput lifecycle', async () => {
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

    await step('[6/8] Cross-session standalone screenshot CLI scaling & Baseline SOF0 verification', async () => {
      const rawOut = JSON.parse(runSync(exe, [
        '--session-screenshot', '--user', user, '--format', 'jpeg', '--quality', '75', '--max-width', '800', '--base64'
      ]));
      const jpgBuf = Buffer.from(rawOut.base64_png || rawOut.base64, 'base64');
      const sof = parseJpegSof0(jpgBuf);
      if (sof.width > 800 || sof.width < 100) throw new Error('unexpected scaled JPEG width: ' + JSON.stringify(sof));
      if (rawOut.path && fs.existsSync(rawOut.path)) { try { fs.rmSync(rawOut.path, { force: true }); } catch (_) {} }
      return { jpegBytes: jpgBuf.length, sof };
    });

    await step('[7/8] Chrome CDP browser automation (listBrowsers, browser-less getTab, typeText, click, scroll)', async () => {
      const chromeExe = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
      if (!fs.existsSync(chromeExe)) return { skipped: 'chrome not installed' };
      const html = '<!doctype html><html><head><meta charset="utf-8"><title>INIT_CDP</title></head>' +
        '<body style="height:2200px;padding:24px">' +
        '<input id="inp" aria-label="QueryBox" placeholder="QueryBox" value="" />' +
        '<button id="btn">RunAction</button><script>document.getElementById("btn").onclick=function(){document.title="DONE:"+document.getElementById("inp").value;};</script>' +
        '</body></html>';
      const srv = http.createServer((req, res) => {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(html);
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
        return cdpInfo;
      } finally {
        try { srv.close(); } catch (_) {}
        cp.spawnSync('powershell', ['-NoProfile', '-Command', 'Get-CimInstance Win32_Process | Where-Object { $_.Name -eq "chrome.exe" -and $_.CommandLine -like "*dbw_e2e_chrome_*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }']);
      }
    });

    await step('[8/8] Clean stdio EOF shutdown & zero-residue session/daemon teardown', async () => {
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
