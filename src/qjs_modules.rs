use super::qjs_host::{canonical, HostState};
use rquickjs::{
    Ctx, Error, Function, Module, Object, Promise, Result, Runtime,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
};
use std::{fs, path::{Path, PathBuf}, sync::{Arc, Mutex}};

fn builtin(name: &str) -> Option<&str> {
    let name = name.strip_prefix("node:").unwrap_or(name);
    Some(match name {
        "std" | "qjs:std" => "std",
        "os" | "qjs:os" => "os",
        "bjson" | "qjs:bjson" => "bjson",
        "sky" | "@oai/sky" => "sky",
        "cua" | "@oai/cua" => "cua",
        "https" => "http",
        "fs" | "path" | "proc" | "child_process" | "http" | "net"
        | "crypto" | "url" | "util" | "events" => name,
        _ => return None,
    })
}

const BUILTIN: &str = "qjs-internal:";
struct QjsResolver(Arc<Mutex<PathBuf>>);
struct QjsLoader;

impl Resolver for QjsResolver {
    fn resolve<'js>(&mut self, _: &Ctx<'js>, base: &str, name: &str, _: Option<ImportAttributes<'js>>) -> Result<String> {
        if let Some(module) = builtin(name) {
            return Ok(format!("{BUILTIN}{module}"));
        }
        let raw = Path::new(name);
        let cwd = self.0.lock().unwrap();
        let base_dir = Path::new(base).parent().filter(|p| p.is_absolute()).unwrap_or(&cwd);
        let path = if raw.is_absolute() { raw.to_path_buf() } else { base_dir.join(raw) };
        let append = |ext: &str| {
            let mut p = path.as_os_str().to_os_string();
            p.push(ext);
            PathBuf::from(p)
        };
        for candidate in [path.clone(), append(".mjs"), append(".js"), path.join("index.mjs"), path.join("index.js")] {
            match fs::metadata(&candidate) {
                Ok(m) if m.is_file() => return canonical(&candidate).map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| Error::new_resolving_message(base, name, e.to_string())),
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.kind() == std::io::ErrorKind::NotADirectory => continue,
                Err(e) => return Err(Error::new_resolving_message(base, name, e.to_string())),
            }
        }
        Err(Error::new_resolving(base, name))
    }
}

impl Loader for QjsLoader {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str, _: Option<ImportAttributes<'js>>) -> Result<Module<'js, Declared>> {
        let source = if let Some(module) = name.strip_prefix(BUILTIN) {
            let lookup: Function = ctx.globals().get("__qjs_builtin")?;
            let exports: Object = lookup.call((module,))?;
            let mut src = format!("const api = globalThis.__qjs_builtin({module:?});\nexport default api;\n");
            for (i, key) in exports.keys::<String>().enumerate() {
                let key = key?;
                if key == "default" { continue; }
                // Export alias strings also work for reserved names, e.g. std.in.
                src.push_str(&format!("const e{i} = api[{key:?}]; export {{ e{i} as {key:?} }};\n"));
            }
            src.into_bytes()
        } else {
            fs::read(name).map_err(|e| Error::new_loading_message(name, e.to_string()))?
        };
        declare(ctx, name, source)
    }
}

pub(super) fn install_loader(rt: &Runtime, state: &HostState) {
    rt.set_loader(QjsResolver(state.cwd.clone()), QjsLoader);
}

fn declare<'js>(ctx: &Ctx<'js>, name: &str, source: Vec<u8>) -> Result<Module<'js, Declared>> {
    let module = Module::declare(ctx.clone(), name, source)?;
    let url = if Path::new(name).is_absolute() {
        let name = if cfg!(windows) { name.replace('\\', "/") } else { name.to_owned() };
        let mut url = if name.starts_with("//") {
            "file:".to_string()
        } else if name.starts_with('/') {
            "file://".to_string()
        } else {
            "file:///".to_string()
        };
        for b in name.bytes() {
            if b.is_ascii_alphanumeric() || b"/:-._~".contains(&b) { url.push(b as char); }
            else { use std::fmt::Write; write!(&mut url, "%{b:02X}").unwrap(); }
        }
        url
    } else { name.strip_prefix(BUILTIN).map_or_else(|| name.to_owned(), |n| format!("qjs:{n}")) };
    module.meta()?.set("url", url)?;
    Ok(module)
}

pub(super) fn evaluate_module<'js>(ctx: &Ctx<'js>, name: Option<&str>, code: Vec<u8>) -> Result<Promise<'js>> {
    match name {
        Some(name) => declare(ctx, name, code)?.eval().map(|(_, promise)| promise),
        None => Module::evaluate(ctx.clone(), "<qjs:eval>", code),
    }
}
