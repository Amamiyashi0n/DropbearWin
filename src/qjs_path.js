(function () {
  'use strict';
  function flavor(win) {
    const sep = win ? '\\' : '/';
    const slash = win ? /[\\/]/ : /\//;
    const split = win ? /[\\/]+/ : /\/+/;
    const check = s => {
      if (typeof s !== 'string') throw new TypeError('path must be a string');
      return s;
    };
    function root(s) {
      if (!win) return s.startsWith('/') ? {device:'', absolute:true, end:1, text:'/'} :
        {device:'', absolute:false, end:0, text:''};
      const unc = /^[\\/]{2}([^\\/]+)[\\/]+([^\\/]+)([\\/]|$)/.exec(s);
      if (unc) return {
        device: '\\\\' + unc[1] + '\\' + unc[2], absolute:true, end:unc[0].length, text:unc[0],
      };
      const drive = /^[a-z]:/i.exec(s);
      const end = drive ? 2 : 0;
      const absolute = slash.test(s[end] || '');
      return {device:drive?.[0] || '', absolute, end:end + Number(absolute), text:s.slice(0, end + Number(absolute))};
    }
    function collapse(s, above) {
      const out = [];
      for (const part of s.split(split)) {
        if (!part || part === '.') continue;
        if (part === '..') {
          if (out.length && out.at(-1) !== '..') out.pop();
          else if (above) out.push(part);
        } else out.push(part);
      }
      return out.join(sep);
    }
    function normalize(s) {
      check(s);
      if (!s) return '.';
      const r = root(s);
      let tail = collapse(s.slice(r.end), !r.absolute);
      if (!tail && !r.absolute) tail = '.';
      if (tail && slash.test(s.at(-1))) tail += sep;
      return r.device + (r.absolute ? sep : '') + tail;
    }
    function resolve(...paths) {
      let device = '', tail = '', absolute = false;
      for (let i = paths.length - 1; i >= -1; --i) {
        let p = i >= 0 ? check(paths[i]) : env.cwd();
        if (i === -1 && !win && __host_platform === 'win32') p = p.replace(/\\/g, '/').replace(/^[a-z]:/i, '');
        if (i === -1 && win && device && root(p).device.toLowerCase() !== device.toLowerCase()) {
          p = env.get('=' + device) || device + sep;
        }
        if (!p) continue;
        const r = root(p);
        if (r.device && device && r.device.toLowerCase() !== device.toLowerCase()) continue;
        if (!device) device = r.device;
        if (!absolute) {
          tail = p.slice(r.end) + sep + tail;
          absolute = r.absolute;
        }
        if (absolute && (!win || device)) break;
      }
      tail = collapse(tail, !absolute);
      return device + (absolute ? sep : '') + tail || '.';
    }
    function join(...paths) {
      const parts = paths.map(check).filter(Boolean);
      if (!parts.length) return '.';
      let s = parts.join(sep);
      if (win && /^[\\/]{2,}/.test(s) && !/^[\\/]{2}[^\\/]/.test(parts[0])) {
        s = sep + s.replace(/^[\\/]+/, '');
      }
      return normalize(s);
    }
    function bounds(s, r) {
      let end = s.length;
      while (end > r.end && slash.test(s[end - 1])) --end;
      let start = end;
      while (start > r.end && !slash.test(s[start - 1])) --start;
      return [start, end];
    }
    function dirname(s) {
      const r = root(check(s)), [start] = bounds(s, r);
      if (start <= r.end) return r.text || '.';
      if (!win && start === 2 && s.startsWith('/')) return '//';
      return s.slice(0, start - 1);
    }
    function basename(s, suffix) {
      check(s);
      if (suffix !== undefined) check(suffix);
      // A bare UNC share still has a final basename, like a drive path.
      const r = win && /^[a-z]:/i.test(s) ? {end:2} : {end:0};
      const [start, end] = bounds(s, r);
      const base = s.slice(start, end);
      return suffix && base.endsWith(suffix) ? base.slice(0, -suffix.length) : base;
    }
    function extension(base) {
      const dot = base.lastIndexOf('.');
      return dot <= 0 || base === '..' ? '' : base.slice(dot);
    }
    function parse(s) {
      const r = root(check(s)), [start, end] = bounds(s, r);
      const base = s.slice(start, end), ext = extension(base);
      return {root:r.text, dir:start <= r.end ? r.text : s.slice(0, start - 1),
        base, ext, name:ext ? base.slice(0, -ext.length) : base};
    }
    function format(o) {
      if (!o || typeof o !== 'object') throw new TypeError('path.format expects an object');
      const dir = o.dir || o.root || '';
      const base = o.base || (o.name || '') + (o.ext && !o.ext.startsWith('.') ? '.' + o.ext : o.ext || '');
      return !dir ? base : dir === o.root ? dir + base : dir + sep + base;
    }
    function relative(from, to) {
      const a = resolve(from), b = resolve(to), ra = root(a), rb = root(b);
      const eq = win ? (x, y) => x.toLowerCase() === y.toLowerCase() : (x, y) => x === y;
      if (!eq(ra.device, rb.device)) return b;
      const as = a.slice(ra.end).split(split).filter(Boolean), bs = b.slice(rb.end).split(split).filter(Boolean);
      let i = 0;
      while (i < as.length && i < bs.length && eq(as[i], bs[i])) ++i;
      return [...Array(as.length - i).fill('..'), ...bs.slice(i)].join(sep);
    }
    function toNamespacedPath(s) {
      if (!win || typeof s !== 'string' || !s) return s;
      const p = resolve(s);
      if (/^\\\\[^?.]/.test(p)) return '\\\\?\\UNC\\' + p.slice(2);
      return /^[A-Za-z]:\\/.test(p) ? '\\\\?\\' + p : s;
    }
    return {join, resolve, normalize, dirname, basename, extname:s => extension(basename(s)),
      isAbsolute:s => root(check(s)).absolute, relative, parse, format, toNamespacedPath, sep,
      delimiter:win ? ';' : ':'};
  }
  const posix = flavor(false), win32 = flavor(true);
  posix.posix = win32.posix = posix;
  posix.win32 = win32.win32 = win32;
  globalThis.path = __host_platform === 'win32' ? win32 : posix;
})();
