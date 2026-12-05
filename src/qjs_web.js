(function () {
  'use strict';
  function view(a) {
    return a instanceof ArrayBuffer ? new Uint8Array(a) :
      ArrayBuffer.isView(a) ? new Uint8Array(a.buffer, a.byteOffset, a.byteLength) : null;
  }
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(input = '') { return __host_encode(String(input).toWellFormed()); }
    encodeInto(input, dest) {
      if (!(dest instanceof Uint8Array)) throw new TypeError('destination must be Uint8Array');
      let read = 0, written = 0;
      for (const c of String(input)) {
        const code = c.codePointAt(0);
        const n = code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
        if (written + n > dest.length) break;
        read += c.length;
        written += n;
      }
      dest.set(this.encode(String(input).slice(0, read)));
      return {read, written};
    }
  }
  class TextDecoder {
    #tail = new Uint8Array(0);
    #bom = false;
    #fatal;
    #ignoreBOM;
    constructor(label = 'utf-8', options = {}) {
      if (!/^(?:unicode-1-1-utf-8|unicode11utf8|unicode20utf8|utf-8|utf8|x-unicode20utf8)$/.test(String(label).trim().toLowerCase())) {
        throw new RangeError('only UTF-8 is supported');
      }
      this.#fatal = Boolean(options.fatal);
      this.#ignoreBOM = Boolean(options.ignoreBOM);
    }
    get encoding() { return 'utf-8'; }
    get fatal() { return this.#fatal; }
    get ignoreBOM() { return this.#ignoreBOM; }
    decode(input, options = {}) {
      let b = input === undefined ? new Uint8Array(0) : view(input);
      if (!b) throw new TypeError('expected a buffer or view');
      if (this.#tail.length) {
        const combined = new Uint8Array(this.#tail.length + b.length);
        combined.set(this.#tail);
        combined.set(b, this.#tail.length);
        b = combined;
      }
      this.#tail = new Uint8Array(0);
      if (options.stream) {
        let i = b.length - 1;
        while (i >= 0 && i > b.length - 4 && (b[i] & 0xc0) === 0x80) --i;
        const needed = b[i] >= 0xc2 && b[i] <= 0xdf ? 2 : b[i] >= 0xe0 && b[i] <= 0xef ? 3 :
          b[i] >= 0xf0 && b[i] <= 0xf4 ? 4 : 0;
        const next = b[i + 1];
        const validPrefix = !(b[i] === 0xe0 && next < 0xa0 || b[i] === 0xed && next >= 0xa0 ||
          b[i] === 0xf0 && next < 0x90 || b[i] === 0xf4 && next >= 0x90);
        if (needed > b.length - i && validPrefix) {
          this.#tail = b.slice(i);
          b = b.subarray(0, i);
        }
      }
      let text;
      try { text = __host_decode(b, this.fatal); }
      catch (e) { throw new TypeError(e.message); }
      if (!this.#bom && text) {
        if (!this.ignoreBOM && text.charCodeAt(0) === 0xfeff) text = text.slice(1);
        this.#bom = true;
      }
      if (!options.stream) this.#bom = false;
      return text;
    }
  }
  const encoder = new TextEncoder();
  const dataBytes = input => view(input) ?? encoder.encode(input);
  const pct = n => '%' + n.toString(16).toUpperCase().padStart(2, '0');
  function encode(input, unsafe) {
    let out = '';
    for (const c of encoder.encode(input)) out += unsafe(c) ? pct(c) : String.fromCharCode(c);
    return out;
  }
  function percentDecode(input, form) {
    const b = encoder.encode(form ? input.replace(/\+/g, ' ') : input);
    const isHex = c => c >= 48 && c <= 57 || (c | 32) >= 97 && (c | 32) <= 102;
    let j = 0;
    for (let i = 0; i < b.length; ++i) {
      if (b[i] === 37 && isHex(b[i + 1]) && isHex(b[i + 2])) {
        b[j++] = parseInt(String.fromCharCode(b[i+1], b[i+2]), 16); i += 2;
      } else b[j++] = b[i];
    }
    return new TextDecoder('utf-8', {ignoreBOM:true}).decode(b.subarray(0, j));
  }
  const formEncode = s => encode(s, n => !/[a-zA-Z0-9*_.-]/.test(String.fromCharCode(n))).replace(/%20/g, '+');
  const formParse = s => s.split('&').filter(Boolean).map(part => {
    const at = part.indexOf('=');
    return at < 0 ? [percentDecode(part, true), ''] :
      [percentDecode(part.slice(0, at), true), percentDecode(part.slice(at + 1), true)];
  });
  let updateParams;
  class URLSearchParams {
    #list = [];
    #notify;
    static { updateParams = (p, query, notify) => { p.#list = formParse(query); p.#notify = notify; }; }
    constructor(init = '') {
      if (typeof init === 'string' || init == null || typeof init !== 'object') this.#list = formParse(String(init ?? '').replace(/^\?/, ''));
      else if (typeof init[Symbol.iterator] === 'function') {
        for (const entry of init) {
          if (typeof entry === 'string' || !entry?.[Symbol.iterator]) throw new TypeError('expected name-value pair');
          const pair = [...entry];
          if (pair.length !== 2) throw new TypeError('expected name-value pair');
          this.#list.push(pair.map(v => String(v).toWellFormed()));
        }
      } else this.#list = Object.entries(init).map(([k, v]) => [k.toWellFormed(), String(v).toWellFormed()]);
    }
    get size() { return this.#list.length; }
    #changed() { this.#notify?.(this.toString()); }
    append(name, value) { this.#list.push([String(name).toWellFormed(), String(value).toWellFormed()]); this.#changed(); }
    delete(name, value) {
      const key = String(name).toWellFormed(), val = value === undefined ? undefined : String(value).toWellFormed();
      this.#list = this.#list.filter(([k, v]) => k !== key || (val !== undefined && v !== val));
      this.#changed();
    }
    get(name) { return this.#list.find(([k]) => k === String(name).toWellFormed())?.[1] ?? null; }
    getAll(name) { return this.#list.filter(([k]) => k === String(name).toWellFormed()).map(([, v]) => v); }
    has(name, value) {
      return this.#list.some(([k, v]) => k === String(name).toWellFormed() && (value === undefined || v === String(value).toWellFormed()));
    }
    set(name, value) {
      const key = String(name).toWellFormed(), val = String(value).toWellFormed();
      const first = this.#list.findIndex(([k]) => k === key);
      if (first < 0) this.#list.push([key, val]);
      else {
        this.#list[first][1] = val;
        this.#list = this.#list.filter(([k], i) => k !== key || i === first);
      }
      this.#changed();
    }
    sort() { this.#list.sort(([a], [b]) => a < b ? -1 : +(a > b)); this.#changed(); }
    *entries() { for (let i = 0; i < this.#list.length; ++i) yield this.#list[i].slice(); }
    *keys() { for (const [k] of this.entries()) yield k; }
    *values() { for (const [, v] of this.entries()) yield v; }
    forEach(fn, thisArg) { for (const [k, v] of this) fn.call(thisArg, v, k, this); }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return this.#list.map(([k, v]) => formEncode(k) + '=' + formEncode(v)).join('&'); }
  }

  const defaultPort = Object.freeze({http:'80', https:'443', ftp:'21', ws:'80', wss:'443', file:''});
  const special = scheme => Object.hasOwn(defaultPort, scheme);
  const control = n => n < 32 || n > 126;
  const set = (extra, n) => control(n) || extra.includes(String.fromCharCode(n));
  const pathEncode = s => encode(s, n => set(' "<>\x60#?{}', n));
  const userEncode = s => encode(s, n => set(' "<>\x60#?{}/:;=@[\\]^|', n));
  const fragEncode = s => encode(s, n => set(' "<>\x60', n));
  const queryEncode = (s, sp) => encode(s, n => set(sp ? ' "#<>\'' : ' "#<>', n));
  const clean = s => String(s).replace(/^[\u0000-\u0020]+|[\u0000-\u0020]+$/g, '').replace(/[\t\r\n]/g, '');
  function punycode(s) {
    const codes = [...s].map(c => c.codePointAt(0));
    let out = codes.filter(c => c < 128).map(c => String.fromCharCode(c)).join('');
    const ascii = out.length;
    let handled = ascii, n = 128, delta = 0, bias = 72;
    if (ascii) out += '-';
    const digit = d => String.fromCharCode(d < 26 ? 97 + d : 22 + d);
    while (handled < codes.length) {
      const m = Math.min(...codes.filter(c => c >= n));
      delta += (m - n) * (handled + 1); n = m;
      for (const c of codes) {
        if (c < n) ++delta;
        if (c !== n) continue;
        let q = delta;
        for (let k = 36; ; k += 36) {
          const t = Math.min(26, Math.max(1, k - bias));
          if (q < t) break;
          out += digit(t + (q - t) % (36 - t));
          q = Math.floor((q - t) / (36 - t));
        }
        out += digit(q);
        let d = Math.floor(delta / (handled === ascii ? 700 : 2)), off = 0;
        d += Math.floor(d / (handled + 1));
        while (d > 455) { d = Math.floor(d / 35); off += 36; }
        bias = off + Math.floor(36 * d / (d + 38));
        delta = 0; ++handled;
      }
      ++delta; ++n;
    }
    return 'xn--' + out;
  }
  function ipv4(host) {
    const p = host.replace(/\.$/, '').split('.');
    const number = s => /^0x[\da-f]*$/i.test(s) ? parseInt(s.slice(2) || '0', 16) :
      /^0[0-7]*$/.test(s) ? parseInt(s, 8) : /^\d+$/.test(s) && !/^0\d/.test(s) ? Number(s) : NaN;
    if (Number.isNaN(number(p.at(-1))) && !/^\d+$/.test(p.at(-1))) return host;
    const nums = p.map(number), tail = nums.pop();
    if (p.length > 4 || !Number.isFinite(tail) || nums.some(n => !(n <= 255)) || tail >= 256 ** (5 - p.length)) {
      throw new TypeError('invalid IPv4 address');
    }
    let val = nums.reduce((v, n, i) => v + n * 256 ** (3 - i), tail);
    return [24,16,8,0].map(shift => (val >>> shift) & 255).join('.');
  }
  function ipv6(raw) {
    let text = raw.slice(1, -1);
    if (text.includes('.')) {
      const i = text.lastIndexOf(':');
      const nums = text.slice(i + 1).split('.');
      if (nums.length !== 4 || nums.some(n => !/^(?:0|[1-9]\d{0,2})$/.test(n) || +n > 255)) throw new TypeError('invalid IPv6 address');
      text = text.slice(0, i + 1) + ((+nums[0] << 8) | +nums[1]).toString(16) + ':' + ((+nums[2] << 8) | +nums[3]).toString(16);
    }
    const pair = text.split('::');
    const parts = s => s ? s.split(':').map(p => /^[\da-f]{1,4}$/i.test(p) ? parseInt(p, 16) : NaN) : [];
    const left = parts(pair[0]), right = parts(pair[1]), count = left.length + right.length;
    if (pair.length > 2 || (pair.length === 1 ? count !== 8 : count >= 8) || [...left, ...right].some(Number.isNaN)) {
      throw new TypeError('invalid IPv6 address');
    }
    const all = [...left, ...Array(8-count).fill(0), ...right];
    let best = -1, len = 1;
    for (let i = 0; i < 8;) {
      if (all[i]) { ++i; continue; }
      const start = i;
      while (i < 8 && !all[i]) ++i;
      if (i - start > len) { best = start; len = i - start; }
    }
    const hex = a => a.map(n => n.toString(16)).join(':');
    return '[' + (best < 0 ? hex(all) : hex(all.slice(0, best)) + '::' + hex(all.slice(best + len))) + ']';
  }
  function host(input, scheme, allowPort = true) {
    let name = input, port = '';
    if (name.startsWith('[')) {
      const end = name.indexOf(']');
      if (end < 0) throw new TypeError('invalid IPv6 address');
      const tail = name.slice(end + 1);
      if (tail && (!allowPort || !tail.startsWith(':'))) throw new TypeError('invalid host');
      port = tail.slice(1); name = ipv6(name.slice(0, end + 1));
    } else {
      const colon = name.indexOf(':');
      if (colon >= 0) {
        if (!allowPort) throw new TypeError('invalid hostname');
        port = name.slice(colon + 1); name = name.slice(0, colon);
      }
      if (special(scheme)) {
        name = percentDecode(name, false).normalize('NFKC').replace(/[\u3002\uff0e\uff61]/g, '.').toLowerCase();
        if (/[%\u0000-\u0020\u007f#/:<>?@[\\\]^|�]/.test(name)) throw new TypeError('invalid host');
        name = ipv4(name.split('.').map(s => /[^\x00-\x7f]/.test(s) ? punycode(s) : s).join('.'));
        if (scheme === 'file' && name === 'localhost') name = '';
        if (scheme !== 'file' && !name) throw new TypeError('missing host');
      } else {
        if (/[\u0000-\u0020\u007f#/:<>?@[\\\]^|]/.test(name)) throw new TypeError('invalid host');
        name = encode(name, control);
      }
    }
    if (port && (!/^\d+$/.test(port) || +port > 65535 || scheme === 'file')) throw new TypeError('invalid port');
    return [name, !port || String(+port) === defaultPort[scheme] ? '' : String(+port)];
  }
  function normalizedPath(input, scheme) {
    const segments = input.split('/'), result = [];
    for (let i = 0; i < segments.length; ++i) {
      const p = segments[i], dot = p.replace(/%2e/gi, '.');
      if (dot === '.' || dot === '..') {
        if (dot === '..' && result.length > 1 && !(scheme === 'file' && result.length === 2 && /^[a-z]:$/i.test(result[1]))) result.pop();
        if (i === segments.length - 1) result.push('');
      } else if (scheme === 'file' && result.length === 1 && /^[a-z]\|$/i.test(p)) result.push(p[0] + ':');
      else result.push(pathEncode(p));
    }
    return result.join('/');
  }
  function parseURL(input, base) {
    let s = clean(input);
    const schemeMatch = /^([a-z][a-z0-9+.-]*):/i.exec(s);
    let scheme = schemeMatch ? schemeMatch[1].toLowerCase() : base?.scheme;
    if (!scheme) throw new TypeError('invalid URL');
    if (schemeMatch) s = s.slice(schemeMatch[0].length);
    let fragment = null, query = null;
    const hash = s.indexOf('#');
    if (hash >= 0) { fragment = fragEncode(s.slice(hash + 1)); s = s.slice(0, hash); }
    const qm = s.indexOf('?');
    if (qm >= 0) { query = queryEncode(s.slice(qm + 1), special(scheme)); s = s.slice(0, qm); }
    if (special(scheme)) s = s.replace(/\\/g, '/');
    const r = {scheme, username:'', password:'', hostname:null, port:'', path:'', opaque:false, query, fragment};
    const relative = !schemeMatch || (base?.scheme === scheme && special(scheme) && !s.startsWith('//'));
    if (base?.opaque && relative) {
      if (s || query !== null || fragment === null) throw new TypeError('invalid relative URL');
      return {...base, fragment};
    }
    let authority = s.startsWith('//');
    if (special(scheme) && scheme !== 'file' && !relative) authority = true;
    if (authority) {
      s = special(scheme) && scheme !== 'file' ? s.replace(/^\/+/, '') : s.slice(2);
      const end = s.indexOf('/');
      let a = end < 0 ? s : s.slice(0, end);
      s = end < 0 ? '' : s.slice(end);
      const at = a.lastIndexOf('@');
      if (at >= 0) {
        if (scheme === 'file') throw new TypeError('credentials in file URL');
        const user = a.slice(0, at), colon = user.indexOf(':');
        r.username = userEncode(colon < 0 ? user : user.slice(0, colon));
        r.password = colon < 0 ? '' : userEncode(user.slice(colon + 1));
        a = a.slice(at + 1);
      }
      if (scheme === 'file' && /^[a-z][:|]$/i.test(a)) { s = '/' + a + s; a = ''; }
      [r.hostname, r.port] = host(a, scheme);
      r.path = normalizedPath(s || (special(scheme) ? '/' : ''), scheme);
    } else if (relative) {
      if (!base) throw new TypeError('invalid relative URL');
      Object.assign(r, base, {fragment, query:s || query !== null ? query : base.query});
      if (s) {
        const drive = scheme === 'file' && /^[a-z][:|](?:\/|$)/i.test(s);
        const baseDir = base.path.slice(0, base.path.lastIndexOf('/') + 1);
        const rooted = s.startsWith('/');
        const fileDrive = scheme === 'file' && rooted && !/^\/[a-z][:|](?:\/|$)/i.test(s) ? /^\/[a-z]:/i.exec(base.path)?.[0] || '' : '';
        r.path = normalizedPath(drive ? '/' + s : rooted ? fileDrive + s : (baseDir || (base.hostname !== null ? '/' : '')) + s, scheme);
      }
    } else if (scheme === 'file') {
      r.hostname = ''; r.path = normalizedPath(s.startsWith('/') ? s : '/' + s, scheme);
    } else if (s.startsWith('/')) r.path = normalizedPath(s, scheme);
    else { r.opaque = true; r.path = encode(s, control); }
    return r;
  }
  class URL {
    #r;
    #params = new URLSearchParams();
    constructor(input, base) {
      this.#r = parseURL(input, base instanceof URL ? base.#r : base === undefined ? undefined : parseURL(base));
      this.#sync();
    }
    #sync() { updateParams(this.#params, this.#r.query ?? '', value => { this.#r.query = value || null; }); }
    static canParse(input, base) { try { new URL(input, base); return true; } catch (_) { return false; } }
    static parse(input, base) { try { return new URL(input, base); } catch (_) { return null; } }
    get href() {
      const r = this.#r;
      const user = r.username || r.password ? r.username + (r.password ? ':' + r.password : '') + '@' : '';
      return r.scheme + ':' + (r.hostname === null ? '' : '//' + user + this.host) + r.path +
        (r.query === null ? '' : '?' + r.query) + (r.fragment === null ? '' : '#' + r.fragment);
    }
    set href(v) { this.#r = parseURL(v); this.#sync(); }
    get origin() {
      if (['http', 'https', 'ftp', 'ws', 'wss'].includes(this.#r.scheme)) return this.protocol + '//' + this.host;
      if (this.#r.scheme === 'blob') {
        const inner = URL.parse(this.#r.path);
        if (inner && ['https:', 'http:'].includes(inner.protocol)) return inner.origin;
      }
      return 'null';
    }
    get protocol() { return this.#r.scheme + ':'; }
    set protocol(v) {
      const r = this.#r, m = /^([a-z][a-z0-9+.-]*):?$/i.exec(String(v));
      if (!m) return;
      const scheme = m[1].toLowerCase();
      if (special(scheme) !== special(r.scheme) || scheme === 'file' && (r.username || r.password || r.port) ||
          r.scheme === 'file' && !r.hostname) return;
      r.scheme = scheme;
      if (r.port === defaultPort[scheme]) r.port = '';
    }
    get username() { return this.#r.username; }
    set username(v) { if (this.hostname && this.protocol !== 'file:') this.#r.username = userEncode(v); }
    get password() { return this.#r.password; }
    set password(v) { if (this.hostname && this.protocol !== 'file:') this.#r.password = userEncode(v); }
    get host() { return this.hostname + (this.port ? ':' + this.port : ''); }
    #host(v, port) {
      if (this.#r.opaque) return;
      const input = clean(v).split(special(this.#r.scheme) ? /[/?#\\]/ : /[/?#]/)[0];
      try {
        const [name, p] = host(input, this.#r.scheme, port);
        this.#r.hostname = name;
        if (port && /:\d+$/.test(input)) this.#r.port = p;
      } catch (_) { /* Invalid component assignments leave the URL unchanged. */ }
    }
    set host(v) { this.#host(v, true); }
    get hostname() { return this.#r.hostname ?? ''; }
    set hostname(v) { this.#host(v, false); }
    get port() { return this.#r.port; }
    set port(v) {
      if (!this.hostname || this.protocol === 'file:') return;
      const text = String(v), p = /^\d+/.exec(text)?.[0];
      if (p === undefined && text !== '' || +p > 65535) return;
      this.#r.port = !p || String(+p) === defaultPort[this.#r.scheme] ? '' : String(+p);
    }
    get pathname() { return this.#r.path; }
    set pathname(v) {
      if (this.#r.opaque) return;
      let p = String(v).replace(/[\t\r\n]/g, '');
      if (special(this.#r.scheme)) p = p.replace(/\\/g, '/');
      this.#r.path = normalizedPath(p.startsWith('/') ? p : '/' + p, this.#r.scheme);
    }
    get search() { return this.#r.query ? '?' + this.#r.query : ''; }
    set search(v) {
      const s = String(v);
      this.#r.query = s ? queryEncode(s.replace(/^\?/, '').replace(/[\t\r\n]/g, ''), special(this.#r.scheme)) : null;
      this.#sync();
    }
    get searchParams() { return this.#params; }
    get hash() { return this.#r.fragment ? '#' + this.#r.fragment : ''; }
    set hash(v) {
      const s = String(v);
      this.#r.fragment = s ? fragEncode(s.replace(/^#/, '').replace(/[\t\r\n]/g, '')) : null;
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }

  class Headers {
    #values = new Map();
    constructor(init) {
      if (init === undefined) return;
      const pairs = init != null && typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init);
      for (const pair of pairs) {
        if (!pair || typeof pair === 'string' || !pair[Symbol.iterator]) throw new TypeError('expected a header pair');
        const entry = [...pair];
        if (entry.length !== 2) throw new TypeError('expected a header pair');
        this.append(...entry);
      }
    }
    #name(n) {
      n = String(n).toLowerCase();
      if (!/^[!#$%&'*+\-.^_\x60|~\da-z]+$/.test(n)) throw new TypeError('invalid header name');
      return n;
    }
    #value(v) {
      v = String(v).replace(/^[\t \r\n]+|[\t \r\n]+$/g, '');
      if (/[\x00\r\n]|[^\x00-\xff]/.test(v)) throw new TypeError('invalid header value');
      return v;
    }
    append(n, v) {
      n = this.#name(n); v = this.#value(v);
      if (!this.#values.has(n)) this.#values.set(n, []);
      this.#values.get(n).push(v);
    }
    set(n, v) { this.#values.set(this.#name(n), [this.#value(v)]); }
    get(n) { return this.#values.get(this.#name(n))?.join(', ') ?? null; }
    getSetCookie() { return [...(this.#values.get('set-cookie') ?? [])]; }
    delete(n) { this.#values.delete(this.#name(n)); }
    has(n) { return this.#values.has(this.#name(n)); }
    *entries() {
      for (const n of [...this.#values.keys()].sort()) {
        if (n === 'set-cookie') for (const v of this.#values.get(n)) yield [n, v];
        else yield [n, this.get(n)];
      }
    }
    *keys() { for (const [k] of this) yield k; }
    *values() { for (const [, v] of this) yield v; }
    forEach(fn, thisArg) { for (const [k, v] of this) fn.call(thisArg, v, k, this); }
    [Symbol.iterator]() { return this.entries(); }
  }
  class Response {
    #bytes;
    #used = false;
    #status; #statusText; #headers; #url;
    constructor(body = null, init = {}) {
      this.#status = init.status ?? 200;
      this.#statusText = String(init.statusText ?? '');
      this.#headers = new Headers(init.headers);
      this.#url = String(init.url ?? '');
      if (!Number.isInteger(this.#status) || this.#status < 200 || this.#status > 599) throw new RangeError('invalid status');
      if (/[\r\n]|[^\x00-\xff]/.test(this.#statusText)) throw new TypeError('invalid status text');
      if (body !== null && [204,205,304].includes(this.#status)) throw new TypeError('status forbids body');
      this.#bytes = body === null ? null : dataBytes(body).slice();
      if (typeof body === 'string' && !this.#headers.has('content-type')) this.#headers.set('content-type', 'text/plain;charset=UTF-8');
    }
    get status() { return this.#status; }
    get statusText() { return this.#statusText; }
    get headers() { return this.#headers; }
    get url() { return this.#url; }
    get ok() { return this.status >= 200 && this.status <= 299; }
    get bodyUsed() { return this.#used; }
    #consume() {
      if (this.#used) throw new TypeError('body already consumed');
      if (!this.#bytes) return new Uint8Array(0);
      this.#used = true;
      return this.#bytes;
    }
    async text() { return new TextDecoder().decode(this.#consume()); }
    async json() { return JSON.parse(await this.text()); }
    async bytes() { return this.#consume(); }
    async arrayBuffer() { return this.#consume().buffer; }
    clone() {
      if (this.#used) throw new TypeError('body already consumed');
      return new Response(this.#bytes, this);
    }
    static json(value, init = {}) {
      const headers = new Headers(init.headers);
      if (!headers.has('content-type')) headers.set('content-type', 'application/json');
      const body = JSON.stringify(value);
      if (body === undefined) throw new TypeError('value is not JSON serializable');
      return new Response(body, {...init, headers});
    }
  }
  const pending = new Map();
  globalThis.__qjs_poll_fetch = () => {
    let count = 0, reply;
    while ((reply = __host_fetch_poll()) != null) {
      const [id, raw, error] = JSON.parse(reply);
      const [resolve, reject] = pending.get(id);
      pending.delete(id);
      ++count;
      if (error !== null) reject(new TypeError(error));
      else resolve(JSON.parse(raw));
    }
    return count ? -1 : pending.size;
  };
  async function fetch(input, init = {}) {
    const url = new URL(input);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') throw new TypeError('fetch requires HTTP or HTTPS');
    if (url.username || url.password) throw new TypeError('credentials in URL');
    url.hash = '';
    const method = String(init.method ?? 'GET').toUpperCase();
    if (!/^[!#$%&'*+\-.^_\x60|~\da-z]+$/i.test(method) || ['CONNECT','TRACE','TRACK'].includes(method)) throw new TypeError('invalid fetch method');
    const headers = new Headers(init.headers);
    let body = init.body;
    if (body != null && (method === 'GET' || method === 'HEAD')) throw new TypeError('GET and HEAD cannot have a body');
    if (body instanceof URLSearchParams) {
      if (!headers.has('content-type')) headers.set('content-type', 'application/x-www-form-urlencoded;charset=UTF-8');
      body = body.toString();
    } else if (typeof body === 'string' && !headers.has('content-type')) headers.set('content-type', 'text/plain;charset=UTF-8');
    const request = JSON.stringify({
      url:url.href, method, headers:Object.fromEntries(headers), bodyB64:body == null ? '' : base64.encode(dataBytes(body)),
      timeoutMs:init.timeoutMs, maxBytes:init.maxBytes, followRedirects:init.redirect !== 'manual' && init.redirect !== 'error',
    });
    const raw = await new Promise((resolve, reject) => {
      pending.set(__host_fetch_start(request), [resolve, reject]);
    });
    if (init.redirect === 'error' && [301,302,303,307,308].includes(raw.status)) throw new TypeError('redirect not permitted');
    return new Response([204,205,304].includes(raw.status) || method === 'HEAD' ? null : base64.decode(raw.bodyB64),
      {status:raw.status, statusText:raw.statusText, url:raw.url ?? url.href, headers:raw.headerPairs});
  }
  function hex(a) { return [...a].map(n => n.toString(16).padStart(2, '0')).join(''); }
  function digest(data, key, output) {
    const b = __host_digest(dataBytes(data), key);
    if (output === 'hex') return hex(b);
    if (output === 'base64') return base64.encode(b);
    if (output === 'bytes' || output === 'binary') return b;
    throw new TypeError('unsupported digest encoding');
  }
  const crypto = {
    getRandomValues(array) {
      if (![Uint8Array,Uint8ClampedArray,Int8Array,Uint16Array,Int16Array,Uint32Array,Int32Array,BigInt64Array,BigUint64Array]
        .some(type => array instanceof type)) throw new TypeError('expected an integer typed array');
      if (array.byteLength > 65536) throw new RangeError('random fill exceeds 65536 bytes');
      __host_random(view(array));
      return array;
    },
    randomUUID() {
      const b = this.getRandomValues(new Uint8Array(16));
      b[6] = (b[6] & 15) | 64; b[8] = (b[8] & 63) | 128;
      const s = hex(b);
      return [s.slice(0,8),s.slice(8,12),s.slice(12,16),s.slice(16,20),s.slice(20)].join('-');
    },
    sha256: (data, encoding = 'hex') => digest(data, undefined, encoding),
    hmacSha256: (key, data, encoding = 'hex') => digest(data, dataBytes(key), encoding),
  };
  Object.assign(globalThis, {TextEncoder, TextDecoder, URL, URLSearchParams, Headers, Response, fetch, crypto});
  Object.assign(hash, {sha256:crypto.sha256, hmacSha256:crypto.hmacSha256});
})();
