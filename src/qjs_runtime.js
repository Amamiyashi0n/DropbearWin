(function () {
  'use strict';
  const bytes = data => typeof data === 'string' ? new TextEncoder().encode(data) :
    ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);
  const decode = data => new TextDecoder('utf-8', {ignoreBOM:true}).decode(data);
  const O_RDONLY = 0, O_WRONLY = 1, O_RDWR = 2, O_CREAT = 64, O_EXCL = 128, O_TRUNC = 512, O_APPEND = 1024;
  const fileFlags = {
    r: O_RDONLY, 'r+': O_RDWR,
    w: O_WRONLY | O_CREAT | O_TRUNC, 'w+': O_RDWR | O_CREAT | O_TRUNC,
    wx: O_WRONLY | O_CREAT | O_TRUNC | O_EXCL, 'wx+': O_RDWR | O_CREAT | O_TRUNC | O_EXCL,
    a: O_WRONLY | O_CREAT | O_APPEND, 'a+': O_RDWR | O_CREAT | O_APPEND,
    ax: O_WRONLY | O_CREAT | O_APPEND | O_EXCL, 'ax+': O_RDWR | O_CREAT | O_APPEND | O_EXCL,
  };
  const index = (n, what) => {
    if (!Number.isSafeInteger(n) || n < 0) throw new RangeError('invalid ' + what);
    return n;
  };
  function bufferView(buffer, offset = 0, len) {
    if (!(buffer instanceof ArrayBuffer) && !ArrayBuffer.isView(buffer)) throw new TypeError('expected a buffer or view');
    const b = bytes(buffer);
    index(offset, 'buffer offset');
    len = len === undefined ? b.length - offset : index(len, 'buffer length');
    if (offset > b.length || len > b.length - offset) throw new RangeError('buffer range out of bounds');
    return b.subarray(offset, offset + len);
  }
  const textRead = fs.read, textWrite = fs.write;
  Object.assign(fs, {
    open(p, flags = 'r', mode = 0o666) {
      if (typeof flags === 'string') {
        const name = flags.replace('b', '');
        if (!Object.hasOwn(fileFlags, name)) throw new TypeError('unknown open mode: ' + flags);
        flags = fileFlags[name];
      }
      return __host_fd_open(String(p), index(flags, 'flags'), mode);
    },
    read(fd, bufOrLen, off, len, pos) {
      if (typeof fd !== 'number') return textRead(fd);
      if (typeof bufOrLen === 'number') {
        const b = new Uint8Array(index(bufOrLen, 'read size'));
        const n = __host_fd_read(fd, b, pos == null ? undefined : index(pos, 'file position'));
        return b.subarray(0, n);
      }
      return __host_fd_read(fd, bufferView(bufOrLen, off, len), pos == null ? undefined : index(pos, 'file position'));
    },
    write(fd, data, off, len, pos) {
      if (typeof fd !== 'number') return textWrite(fd, data);
      return __host_fd_write(fd, bufferView(bytes(data), off, len), pos == null ? undefined : index(pos, 'file position'));
    },
    seek(fd, off, whence = 0) {
      if (!Number.isSafeInteger(off) || ![0, 1, 2].includes(whence)) throw new RangeError('invalid seek');
      return __host_fd_seek(fd, off, whence);
    },
    fstat: fd => JSON.parse(__host_fd_stat(fd)),
    fsync: fd => __host_fd_sync(fd),
    close: fd => __host_fd_close(fd),
    lstat: p => JSON.parse(__host_fs_stat(String(p), false)),
    realpath: p => __host_fs_realpath(String(p)),
    symlink: (target, p, type) => __host_fs_symlink(String(target), String(p),
      type === undefined ? undefined : type === 'dir' || type === 'junction' || type === true),
    readlink: p => __host_fs_readlink(String(p)),
    chmod: (p, mode) => __host_fs_chmod(String(p), typeof mode === 'boolean' ? +mode : index(mode, 'mode'), typeof mode === 'boolean'),
  });
  function walk(dir, opts = {}) {
    const results = [], seen = new Set();
    const stack = [[String(dir), 0]];
    const depth = opts.maxDepth ?? Infinity;
    while (stack.length) {
      const [folder, level] = stack.pop();
      if (opts.followSymlinks) {
        const key = fs.realpath(folder);
        if (seen.has(key)) continue;
        seen.add(key);
      }
      const subdirs = [];
      for (const name of fs.readdir(folder)) {
        if (opts.dot === false && name.startsWith('.')) continue;
        const file = path.join(folder, name);
        let stat = fs.lstat(file);
        if (opts.followSymlinks && stat.is_symlink) stat = fs.stat(file);
        if ((stat.is_dir && opts.dirs !== false) || (!stat.is_dir && opts.files !== false)) {
          results.push(opts.withFileTypes ? {path:file, name, ...stat} : file);
        }
        if (stat.is_dir && level < depth) subdirs.push([file, level + 1]);
      }
      for (let i = subdirs.length - 1; i >= 0; --i) stack.push(subdirs[i]);
    }
    return results;
  }
  function glob(pattern, opts = {}) {
    const portable = s => path.sep === '\\' ? s.replace(/\\/g, '/') : s;
    const original = String(pattern);
    let spec = portable(original);
    const absolute = path.isAbsolute(original);
    let root = opts.cwd ?? env.cwd();
    const wildcard = spec.search(/[*?[\{]/);
    if (wildcard < 0) return fs.exists(path.resolve(root, original)) ? [path.normalize(original)] : [];
    const slash = spec.lastIndexOf('/', wildcard);
    if (slash >= 0) {
      root = path.resolve(root, spec.slice(0, slash + 1));
      spec = spec.slice(slash + 1);
    }
    const escape = s => s.replace(/[|\\{}()[\]^$+?.*]/g, '\\$&');
    function regex(s) {
      let out = '';
      for (let i = 0; i < s.length; ++i) {
        const c = s[i];
        if (c === '*' && s[i + 1] === '*' && (i === 0 || s[i - 1] === '/') && (i + 2 === s.length || s[i + 2] === '/')) {
          out += s[i + 2] === '/' ? '(?:[^/]+/)*' : '.*';
          i += s[i + 2] === '/' ? 2 : 1;
        } else if (c === '*') out += '[^/]*';
        else if (c === '?') out += '[^/]';
        else if (c === '[' && s.indexOf(']', i + 1) > i + 1) {
          const end = s.indexOf(']', i + 1);
          out += '(?!/)[' + s.slice(i + 1, end).replace(/^!/, '^') + ']';
          i = end;
        } else if (c === '{' && s.indexOf('}', i + 1) > i + 1) {
          const end = s.indexOf('}', i + 1);
          out += '(?:' + s.slice(i + 1, end).split(',').map(regex).join('|') + ')';
          i = end;
        } else out += escape(c);
      }
      return out;
    }
    const match = new RegExp('^' + regex(spec) + '$', (opts.nocase ?? path.sep === '\\') ? 'i' : '');
    const maxDepth = spec.includes('**') ? opts.maxDepth : Math.min(opts.maxDepth ?? Infinity, spec.split('/').length - 1);
    if (!fs.exists(root)) return [];
    return walk(root, {...opts, maxDepth, withFileTypes:false}).filter(p => match.test(portable(path.relative(root, p))))
      .map(p => absolute ? p : path.relative(opts.cwd ?? env.cwd(), p)).sort();
  }
  Object.assign(fs, {walk, glob});
  Object.assign(env, {
    set: (k, v) => __host_env_set(String(k), String(v)),
    unset: k => __host_env_set(String(k), undefined),
    chdir: dir => __host_chdir(String(dir)),
  });
  function signal(s) {
    if (typeof s === 'string') {
      const n = {SIGHUP:1, SIGINT:2, SIGQUIT:3, SIGKILL:9, SIGTERM:15, SIGSTOP:19}[s];
      if (n === undefined) throw new TypeError('unknown signal: ' + s);
      return n;
    }
    return index(s, 'signal');
  }
  Object.assign(proc, {pid: __host_pid(), kill: (pid, sig = 15) => __host_kill(index(pid, 'PID'), signal(sig))});
  globalThis.sleep = ms => __host_sleep(Number(ms));
  globalThis.scriptArgs = ARGS;

  const shell = (cmd, options) => __host_platform === 'win32' ?
    proc.exec(env.get('ComSpec') || 'cmd.exe', ['/d', '/c', String(cmd)], options) :
    proc.exec('/bin/sh', ['-c', String(cmd)], options);
  const child = {
    ...proc,
    spawnSync(file, args = [], opts = {}) {
      if (!Array.isArray(args)) { opts = args; args = []; }
      const r = proc.exec(file, args, {...opts, bg:false, stdin:opts.input ?? opts.stdin, timeoutMs:opts.timeout ?? opts.timeoutMs});
      return {...r, status:r.exitCode, signal:null,
        stdout: opts.encoding ? r.stdout : r.stdoutBytes, stderr: opts.encoding ? r.stderr : r.stderrBytes};
    },
    execFileSync(file, args = [], opts = {}) {
      const r = child.spawnSync(file, args, opts);
      if (!r.ok) throw Object.assign(new Error('command failed: ' + file), r);
      return r.stdout;
    },
    execSync(cmd, opts = {}) {
      const r = shell(cmd, {...opts, stdin:opts.input ?? opts.stdin, timeoutMs:opts.timeout ?? opts.timeoutMs});
      if (!r.ok) throw Object.assign(new Error('command failed: ' + cmd), r, {status:r.exitCode});
      return opts.encoding ? r.stdout : r.stdoutBytes;
    },
  };

  function inspect(value, opts = {}, level = 0, seen = new Set()) {
    if (typeof value === 'string') return JSON.stringify(value);
    if (typeof value === 'bigint') return String(value) + 'n';
    if (typeof value === 'function') return '[Function' + (value.name ? ': ' + value.name : '') + ']';
    if (!value || typeof value !== 'object') return String(value);
    if (value instanceof Error) return value.stack || String(value);
    if (value instanceof Date || value instanceof RegExp) return String(value);
    if (seen.has(value)) return '[Circular]';
    if (level > (opts.depth ?? 2)) return Array.isArray(value) ? '[Array]' : '[Object]';
    seen.add(value);
    const recur = x => inspect(x, opts, level + 1, seen);
    const result = Array.isArray(value) ? '[' + value.map(recur).join(', ') + ']' :
      '{ ' + Object.entries(value).map(([k, v]) => k + ': ' + recur(v)).join(', ') + ' }';
    seen.delete(value);
    return result;
  }
  function format(first, ...values) {
    if (typeof first !== 'string') return [first, ...values].map(v => typeof v === 'string' ? v : inspect(v)).join(' ');
    if (!values.length) return first;
    let i = 0;
    const line = first.replace(/%[sdifjoO%]/g, k => {
      if (k === '%%') return '%';
      if (i >= values.length) return k;
      const v = values[i++];
      switch (k) {
        case '%s': return v && typeof v === 'object' ? inspect(v, {depth:0}) : String(v);
        case '%d': return String(Number(v));
        case '%i': return String(parseInt(v, 10));
        case '%f': return String(parseFloat(v));
        case '%j': try { return JSON.stringify(v); } catch (_) { return '[Circular]'; }
        default: return inspect(v);
      }
    });
    return line + values.slice(i).map(v => ' ' + (typeof v === 'string' ? v : inspect(v))).join('');
  }
  function promisify(fn) {
    if (typeof fn !== 'function') throw new TypeError('expected function');
    return function (...args) {
      return new Promise((resolve, reject) => fn.call(this, ...args, (err, value) => err ? reject(err) : resolve(value)));
    };
  }

  class EventEmitter {
    #events = new Map();
    #limit = 10;
    static defaultMaxListeners = 10;
    constructor() { this.#limit = EventEmitter.defaultMaxListeners; }
    setMaxListeners(n) { this.#limit = index(n, 'max listeners'); return this; }
    getMaxListeners() { return this.#limit; }
    eventNames() { return [...this.#events.keys()]; }
    rawListeners(name) { return [...(this.#events.get(name) || [])]; }
    listeners(name) { return this.rawListeners(name).map(fn => fn.listener || fn); }
    listenerCount(name, fn) { const arr = this.listeners(name); return fn ? arr.filter(f => f === fn).length : arr.length; }
    #add(name, fn, prepend) {
      if (typeof fn !== 'function') throw new TypeError('listener must be a function');
      this.emit('newListener', name, fn.listener || fn);
      if (!this.#events.has(name)) this.#events.set(name, []);
      this.#events.get(name)[prepend ? 'unshift' : 'push'](fn);
      return this;
    }
    on(name, fn) { return this.#add(name, fn, false); }
    addListener(name, fn) { return this.on(name, fn); }
    prependListener(name, fn) { return this.#add(name, fn, true); }
    #once(name, fn, prepend) {
      if (typeof fn !== 'function') throw new TypeError('listener must be a function');
      const wrapped = (...args) => { this.off(name, wrapped); return fn.apply(this, args); };
      wrapped.listener = fn;
      return this.#add(name, wrapped, prepend);
    }
    once(name, fn) { return this.#once(name, fn, false); }
    prependOnceListener(name, fn) { return this.#once(name, fn, true); }
    off(name, fn) {
      const arr = this.#events.get(name);
      if (!arr) return this;
      const i = arr.findLastIndex(f => f === fn || f.listener === fn);
      if (i !== -1) {
        const [removed] = arr.splice(i, 1);
        if (!arr.length) this.#events.delete(name);
        this.emit('removeListener', name, removed.listener || removed);
      }
      return this;
    }
    removeListener(name, fn) { return this.off(name, fn); }
    removeAllListeners(name) {
      if (arguments.length) this.rawListeners(name).reverse().forEach(fn => this.off(name, fn));
      else {
        for (const n of this.eventNames()) if (n !== 'removeListener') this.removeAllListeners(n);
        this.removeAllListeners('removeListener');
      }
      return this;
    }
    emit(name, ...args) {
      const arr = this.rawListeners(name);
      if (!arr.length && name === 'error') throw args[0] instanceof Error ? args[0] : new Error('Unhandled error event: ' + args[0]);
      arr.forEach(fn => fn.apply(this, args));
      return arr.length > 0;
    }
  }
  function once(emitter, name) {
    return new Promise((resolve, reject) => {
      const failed = err => { emitter.off(name, done); reject(err); };
      const done = (...args) => { emitter.off('error', failed); resolve(args); };
      emitter.once(name, done);
      if (name !== 'error') emitter.once('error', failed);
    });
  }

  const SEEK_SET = 0, SEEK_CUR = 1, SEEK_END = 2;
  function sprintf(fmt, ...args) {
    let i = 0;
    return String(fmt).replace(/%([-+ 0#]*)(\*|\d+)?(?:\.(\*|\d+))?(?:hh|h|ll|l|z)?([%csdiuoxXfFeEgG])/g,
      (_, flags, width, precision, type) => {
        if (type === '%') return '%';
        width = width === '*' ? Number(args[i++]) : Number(width || 0);
        precision = precision === '*' ? Number(args[i++]) : precision === undefined ? undefined : Number(precision);
        const v = args[i++];
        let s, prefix = '';
        if (type === 's') s = precision === undefined ? String(v) : String(v).slice(0, precision);
        else if (type === 'c') s = typeof v === 'string' ? v[0] ?? '' : String.fromCodePoint(Number(v));
        else if ('diuoxX'.includes(type)) {
          const signed = type === 'd' || type === 'i';
          const n = signed ? Math.trunc(Number(v)) : typeof v === 'bigint' ? BigInt.asUintN(64, v) : Number(v) >>> 0;
          const base = type === 'o' ? 8 : 'xX'.includes(type) ? 16 : 10;
          s = (n < 0 ? -n : n).toString(base);
          if (type === 'X') s = s.toUpperCase();
          if (precision !== undefined) s = s.padStart(precision, '0');
          prefix = n < 0 ? '-' : signed && flags.includes('+') ? '+' : signed && flags.includes(' ') ? ' ' :
            flags.includes('#') && n && base !== 10 ? (base === 8 ? '0' : type === 'X' ? '0X' : '0x') : '';
        } else {
          const n = Number(v), abs = Math.abs(n), p = precision ?? 6, c = type.toLowerCase();
          s = c === 'e' ? abs.toExponential(p) : c === 'g' ? String(Number(abs.toPrecision(p || 1))) : abs.toFixed(p);
          if (type === type.toUpperCase()) s = s.toUpperCase();
          prefix = n < 0 || Object.is(n, -0) ? '-' : flags.includes('+') ? '+' : flags.includes(' ') ? ' ' : '';
        }
        const pad = Math.max(0, Math.abs(width) - prefix.length - s.length);
        if (flags.includes('-') || width < 0) return prefix + s + ' '.repeat(pad);
        return flags.includes('0') && type !== 's' && type !== 'c' ? prefix + '0'.repeat(pad) + s : ' '.repeat(pad) + prefix + s;
      });
  }
  function stream(fd, api, seekable) {
    let closed = false, atEnd = false;
    const check = () => { if (closed) throw new Error('file is closed'); };
    const read = b => {
      check();
      if (!api.read) throw new Error('file is not readable');
      if (!b.length) return 0;
      const n = api.read(b);
      atEnd = !n;
      return n;
    };
    const write = b => {
      check();
      if (!api.write) throw new Error('file is not writable');
      return api.write(b);
    };
    const getLine = () => {
      // Chunked seek-back keeps the file offset and binary stream methods coherent.
      if (!seekable) {
        const line = [], one = new Uint8Array(1);
        while (read(one) && one[0] !== 10) line.push(one[0]);
        return !line.length && atEnd ? null : decode(new Uint8Array(line)).replace(/\r$/, '');
      }
      const chunks = [], chunk = new Uint8Array(4096);
      let n;
      while ((n = read(chunk)) !== 0) {
        const end = chunk.subarray(0, n).indexOf(10);
        if (end >= 0) {
          api.seek(end + 1 - n, SEEK_CUR);
          chunks.push(chunk.slice(0, end));
          break;
        }
        // Preserve UTF-8 sequences spanning chunks by decoding once below.
        chunks.push(chunk.slice(0, n));
      }
      if (!chunks.length && !n) return null;
      const decoder = new TextDecoder('utf-8', {ignoreBOM:true});
      return (chunks.map(part => decoder.decode(part, {stream:true})).join('') + decoder.decode()).replace(/\r$/, '');
    };
    const put = s => {
      const b = bytes(String(s));
      let at = 0;
      while (at < b.length) {
        const n = write(b.subarray(at));
        if (!n) throw new Error('file write made no progress');
        at += n;
      }
    };
    return {
      puts: put, printf: (fmt, ...args) => put(sprintf(fmt, ...args)),
      flush() { check(); api.flush?.(); },
      seek(off, whence = SEEK_SET) {
        check();
        if (!api.seek) throw new Error('file is not seekable');
        api.seek(off, whence); atEnd = false;
        return 0;
      },
      tell() { check(); return api.seek ? api.seek(0, SEEK_CUR) : -1; },
      read: (b, off, len) => read(bufferView(b, off, len)),
      write: (b, off, len) => write(bufferView(typeof b === 'string' ? bytes(b) : b, off, len)),
      readAsString(max = Infinity) {
        if (max !== Infinity) index(max, 'read size');
        const decoder = new TextDecoder('utf-8', {ignoreBOM:true});
        const result = [], b = new Uint8Array(Math.min(65536, max));
        let left = max;
        while (left > 0) {
          const chunk = left < b.length ? b.subarray(0, left) : b;
          const n = read(chunk);
          if (!n) break;
          result.push(decoder.decode(chunk.subarray(0, n), {stream:true}));
          left -= n;
        }
        return result.join('') + decoder.decode();
      },
      getline: getLine,
      eof() { check(); return atEnd; },
      close() { check(); closed = true; return api.close?.() ?? 0; },
      fileno() { return closed ? -1 : fd; },
    };
  }
  function memoryInput(input) {
    let offset = 0;
    return {
      read(b) {
        const data = input.subarray(offset, offset + b.length);
        b.set(data); offset += data.length;
        return data.length;
      },
    };
  }
  const localScripts = [];
  function moduleCandidates(base, seen = new Set()) {
    for (const file of [base, base + '.js', base + '.cjs', base + '.json']) {
      if (fs.exists(file) && fs.stat(file).is_file) return fs.realpath(file);
    }
    if (!fs.exists(base) || !fs.stat(base).is_dir) return null;
    const canonical = fs.realpath(base);
    if (seen.has(canonical)) return null;
    seen.add(canonical);
    const pkg = path.join(base, 'package.json');
    if (fs.exists(pkg)) {
      const main = fs.readJson(pkg)?.main;
      if (typeof main === 'string' && main) {
        const file = moduleCandidates(path.resolve(base, main), seen);
        if (file) return file;
      }
    }
    for (const name of ['index.js', 'index.json']) {
      const file = path.join(base, name);
      if (fs.exists(file) && fs.stat(file).is_file) return fs.realpath(file);
    }
    return null;
  }
  const modules = new Map();
  function requireFrom(spec, file) {
    const id = String(spec);
    const native = builtin(id);
    if (native) return native;
    const here = file ? path.dirname(file) : env.cwd();
    let resolved;
    if (path.isAbsolute(id) || /^\.{1,2}(?:[/\\]|$)/.test(id)) {
      resolved = moduleCandidates(path.resolve(here, id));
    } else {
      for (const dir of globalThis.__cuaNodeModuleDirs) {
        resolved = moduleCandidates(path.resolve(dir, id));
        if (resolved) break;
      }
      for (let dir = here; !resolved; ) {
        if (path.basename(dir) !== 'node_modules') resolved = moduleCandidates(path.join(dir, 'node_modules', id));
        const parent = path.dirname(dir);
        if (parent === dir) break;
        dir = parent;
      }
    }
    if (!resolved) throw new Error("Cannot find module '" + id + "'" + (file ? " from '" + file + "'" : ''));
    const key = path.sep === '\\' ? resolved.toLowerCase() : resolved;
    if (modules.has(key)) return modules.get(key).exports;
    const mod = {exports:{}, id:resolved, filename:resolved, loaded:false};
    const localRequire = spec => requireFrom(spec, resolved);
    mod.require = localRequire;
    modules.set(key, mod);
    try {
      const code = fs.readFile(resolved).replace(/^\uFEFF/, '');
      if (resolved.toLowerCase().endsWith('.json')) mod.exports = JSON.parse(code);
      else new Function('exports', 'require', 'module', '__filename', '__dirname',
        code.replace(/^#![^\r\n]*/, '')).call(mod.exports, mod.exports, localRequire, mod, resolved, path.dirname(resolved));
      mod.loaded = true;
      return mod.exports;
    } catch (e) {
      modules.delete(key);
      throw e;
    }
  }
  globalThis.require = id => requireFrom(id, localScripts.at(-1) ?? __host_script());

  function parseExtJSON(source) {
    // Normalize only syntax tokens, not quoted strings or comment contents.
    const tokens = /"(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|\/\/[^\r\n]*|\/\*[\s\S]*?\*\/|[a-zA-Z_$][\w$]*|(?:[+-]?(?:0[xX][\da-fA-F]+|(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?))|[^\s]/g;
    const t = String(source).match(tokens)?.filter(s => !s.startsWith('//') && !s.startsWith('/*')) ?? [];
    return JSON.parse(t.map((s, i) => {
      if (s === ',' && ['}', ']'].includes(t[i + 1])) return '';
      if (s.startsWith("'")) {
        let out = '';
        for (let j = 1; j < s.length - 1; ++j) {
          if (s[j] !== '\\') { out += s[j]; continue; }
          const c = s[++j];
          if (c === 'u' || c === 'x') {
            const hex = s.slice(j + 1, j + (c === 'u' ? 5 : 3));
            if (!/^[\da-f]+$/i.test(hex) || hex.length !== (c === 'u' ? 4 : 2)) throw new SyntaxError('invalid escape');
            out += String.fromCharCode(parseInt(hex, 16)); j += hex.length;
          } else out += ({n:'\n', r:'\r', t:'\t', b:'\b', f:'\f', v:'\v', '0':'\0', '\n':''})[c] ?? c;
        }
        return JSON.stringify(out);
      }
      if (/^[a-z_$]/i.test(s) && t[i + 1] === ':') return JSON.stringify(s);
      if (/^[+\-.\d]/.test(s) && s.length > 1 && Number.isFinite(Number(s))) return String(Number(s));
      return s;
    }).join(' '));
  }

  const Errno = Object.freeze({
    EPERM:1, ENOENT:2, EIO:5, EBADF:9, EACCES:13, EBUSY:16, EEXIST:17,
    ENOTDIR:20, EISDIR:21, EINVAL:22, ENOSPC:28, EPIPE:32, ENOSYS:38,
  });
  function ioResult(op, error) {
    try { return op(); }
    catch (e) {
      if (typeof e.errno !== 'number') throw e;
      return error(e.errno);
    }
  }
  const status = op => ioResult(() => op() ?? 0, e => -e);
  const pair = op => ioResult(() => [op(), 0], e => [null, -e]);
  const std = {
    evalScript: source => (0, eval)(String(source)),
    loadScript(file) {
      const p = fs.realpath(file);
      const previous = [globalThis.__filename, globalThis.__dirname];
      localScripts.push(p);
      globalThis.__filename = p;
      globalThis.__dirname = path.dirname(p);
      try { return std.evalScript(fs.readFile(p)); }
      finally { localScripts.pop(); [globalThis.__filename, globalThis.__dirname] = previous; }
    },
    loadFile: (p, options) => ioResult(() => {
      const data = fs.readBytes(p);
      return options?.binary ? data : decode(data);
    }, () => null),
    writeFile: (p, data = '') => fs.writeFile(p, data),
    open(p, flags, error) {
      return ioResult(() => {
        const fd = fs.open(p, flags);
        if (error !== undefined) error.errno = 0;
        return stream(fd, {
          read:b => fs.read(fd, b), write:b => fs.write(fd, b),
          seek:(pos, whence) => fs.seek(fd, pos, whence), close:() => fs.close(fd),
        }, true);
      }, errno => {
        if (error !== undefined) error.errno = errno;
        return null;
      });
    },
    in: stream(0, __host_tty[0] && !__host_input.length ? {read:__host_stdin_read} : memoryInput(__host_input)),
    out: stream(1, {write:__host_stdout_bytes}),
    err: stream(2, {write:__host_stderr_bytes}),
    popen(cmd, mode, error) {
      if (!['r','rb','w','wb'].includes(mode)) throw new TypeError('popen mode must be r or w');
      return ioResult(() => {
        const fd = __host_popen(String(cmd), mode.startsWith('w'));
        if (error !== undefined) error.errno = 0;
        return stream(fd, {
          read:b => fs.read(fd, b), write:b => fs.write(fd, b), close:() => fs.close(fd),
        });
      }, errno => {
        if (error !== undefined) error.errno = errno;
        return null;
      });
    },
    getenv: k => env.get(k) ?? undefined, setenv: env.set, unsetenv:env.unset, getenviron:env.all,
    sprintf, printf:(fmt, ...args) => std.out.printf(fmt, ...args), puts:s => std.out.puts(s),
    gc:__host_gc, exit:globalThis.exit, parseExtJSON, Error:Errno, SEEK_SET, SEEK_CUR, SEEK_END,
  };
  function osStat(op, p) {
    return pair(() => {
      const m = op(p);
      return {...m, atime:m.atimeMs, mtime:m.mtimeMs, ctime:m.ctimeMs};
    });
  }
  const os = {
    open:(p, flags, mode) => status(() => fs.open(p, flags, mode)),
    close:fd => status(() => fd < 3 && fd >= 0 ? [std.in,std.out,std.err][fd].close() : fs.close(fd)),
    read:(fd, b, off, len) => status(() => fd === 0 ? std.in.read(b, off, len) : fs.read(fd, b, off, len)),
    write:(fd, b, off, len) => status(() => fd === 1 || fd === 2 ? (fd === 1 ? std.out : std.err).write(b, off, len) : fs.write(fd, b, off, len)),
    seek:(fd, off, whence) => status(() => typeof off === 'bigint' ?
      BigInt(__host_fd_seek_big(fd, String(off), whence ?? 0)) : fs.seek(fd, off, whence)),
    stat:p => osStat(fs.stat, p), lstat:p => osStat(fs.lstat, p),
    readdir:p => pair(() => ['.', '..', ...fs.readdir(p)]),
    mkdir:(p, mode = 0o777) => status(() => __host_os_mkdir(String(p), mode)),
    remove:p => status(() => __host_os_remove(String(p))),
    rename:(a, b) => status(() => fs.rename(a, b)),
    realpath:p => pair(() => fs.realpath(p)),
    getcwd:() => [env.cwd(), 0],
    chdir:p => status(() => env.chdir(p)),
    symlink:(a, b, type) => status(() => fs.symlink(a, b, type)),
    readlink:p => pair(() => fs.readlink(p)),
    isatty:fd => Boolean(__host_tty[fd]), ttyGetWinSize:fd => __host_tty[fd] ? JSON.parse(__host_tty_size(fd)) : null,
    sleep:globalThis.sleep, sleepAsync:ms => new Promise(resolve => setTimeout(resolve, ms)),
    now:() => __host_monotonic_ms(), setTimeout, clearTimeout,
    platform:__host_platform, kill:(pid, sig) => status(() => proc.kill(pid, sig)), getpid:() => proc.pid,
    O_RDONLY, O_WRONLY, O_RDWR, O_CREAT, O_EXCL, O_TRUNC, O_APPEND, SEEK_SET, SEEK_CUR, SEEK_END,
    S_IFMT:0o170000, S_IFIFO:0o010000, S_IFCHR:0o020000, S_IFDIR:0o040000, S_IFBLK:0o060000,
    S_IFREG:0o100000, S_IFLNK:0o120000, S_IFSOCK:0o140000, S_ISGID:0o2000, S_ISUID:0o4000,
  };
  const bjson = {
    write:value => __host_bjson_write(value).buffer,
    read(buffer, off, len) { return __host_bjson_read(bufferView(buffer, off, len)); },
  };
  const events = Object.assign(EventEmitter, {EventEmitter, once});
  const builtins = {fs, path, proc, child_process:child, http, https:http, net, crypto, url:{URL, URLSearchParams},
    util:{format, inspect, promisify, TextEncoder, TextDecoder}, events, std, os, bjson,
    sky:{ get sky() { return globalThis.sky; }, get cua() { return globalThis.cua; } },
    cua:{ get cua() { return globalThis.cua; }, get sky() { return globalThis.sky; } }};
  const aliases = {'qjs:std':'std', 'qjs:os':'os', 'qjs:bjson':'bjson', '@oai/sky':'sky', '@oai/cua':'cua'};
  function builtin(id) {
    const clean = id.startsWith('node:') ? id.slice(5) : id;
    const name = Object.hasOwn(aliases, clean) ? aliases[clean] : clean;
    return Object.hasOwn(builtins, name) ? builtins[name] : undefined;
  }
  Object.defineProperty(globalThis, '__qjs_builtin', {value:builtin});
})();
