//! Script measures: Lua 5.1 scripts the way skins use them (`Initialize`, `Update`, and the
//! `SKIN` / `SELF` objects). Written from the public Rainmeter documentation; only the commonly
//! used calls exist, and the Lua runs sandboxed (no files, no processes, bounded memory and time).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Value, VmState};

use super::ini::Section;

const MEMORY_LIMIT: usize = 16 << 20;
/// One hook tick is 100 000 VM instructions; a call that needs more than this many is cut off.
const MAX_TICKS: u32 = 50;
const REFRESH: Duration = Duration::from_millis(900);

/// What the script can ask the skin for.
pub trait Host {
    fn variable(&self, name: &str) -> Option<String>;
    fn replace(&self, text: &str) -> String;
    fn number(&self, measure: &str) -> Option<f64>;
    fn text(&self, measure: &str) -> Option<String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    Num(f64),
    Text(String),
}

impl Out {
    pub fn number(&self) -> f64 {
        match self {
            Out::Num(n) => *n,
            Out::Text(t) => t.trim().parse().unwrap_or(0.0),
        }
    }
}

// SKIN and SELF, built on the host functions the runner installs before each call.
const PRELUDE: &str = r#"
local M = {}
M.__index = M
function M:GetName() return self.name end
function M:GetValue() return __num(self.name) or 0 end
function M:GetStringValue() return __text(self.name) or "" end
function M:GetNumberOption(n, d) return d or 0 end
SKIN = {}
function SKIN:GetVariable(n, d) local v = __var(n); if v == nil then return d or "" end return v end
function SKIN:ReplaceVariables(s) return __replace(tostring(s)) end
function SKIN:GetMeasure(n) if __num(n) == nil then return nil end return setmetatable({ name = n }, M) end
function SKIN:GetMeter(n) return nil end
function SKIN:Bang(...) end
function SKIN:MakePathAbsolute(p) return p end
function SKIN:GetX() return 0 end
function SKIN:GetY() return 0 end
SELF = {}
function SELF:GetName() return __name end
function SELF:GetOption(n, d) local v = __opt(n); if v == nil then return d or "" end return v end
function SELF:GetNumberOption(n, d) return tonumber(__opt(n)) or d or 0 end
function SELF:GetVariable(n, d) return SKIN:GetVariable(n, d) end
function SELF:ReplaceVariables(s) return __replace(tostring(s)) end
function SELF:GetValue() return 0 end
function print(...) end
"#;

pub struct Script {
    lua: Lua,
    name: String,
    options: Section,
    ticks: Arc<AtomicU32>,
    inited: Cell<bool>,
    running: Cell<bool>,
    last: RefCell<Option<(Instant, Out)>>,
}

impl Script {
    pub fn new(name: &str, source: &str, options: Section) -> Result<Self, String> {
        let libs = StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::OS;
        let lua = Lua::new_with(libs, LuaOptions::default()).map_err(|e| e.to_string())?;
        lua.set_memory_limit(MEMORY_LIMIT).map_err(|e| e.to_string())?;
        let ticks = Arc::new(AtomicU32::new(0));
        let counter = ticks.clone();
        lua.set_hook(HookTriggers::new().every_nth_instruction(100_000), move |_, _| {
            if counter.fetch_add(1, Ordering::Relaxed) >= MAX_TICKS {
                Err(mlua::Error::runtime("script ran too long"))
            } else {
                Ok(VmState::Continue)
            }
        });
        // No files or processes: skins from the internet are untrusted.
        lua.load(
            r#"dofile = nil; loadfile = nil; require = nil
               local keep = { time = os.time, date = os.date, clock = os.clock, difftime = os.difftime }
               os = keep"#,
        )
        .exec()
        .map_err(|e| e.to_string())?;
        lua.load(PRELUDE).exec().map_err(|e| e.to_string())?;
        ticks.store(0, Ordering::Relaxed);
        lua.load(source).set_name(name).exec().map_err(|e| e.to_string())?;
        Ok(Self { lua, name: name.to_string(), options, ticks, inited: Cell::new(false), running: Cell::new(false), last: RefCell::new(None) })
    }

    /// Runs `Update` (and `Initialize` the first time), at most about once a second.
    pub fn run(&self, host: &dyn Host) -> Out {
        if let Some((at, out)) = &*self.last.borrow() {
            if self.running.get() || at.elapsed() < REFRESH {
                return out.clone();
            }
        }
        if self.running.get() {
            return Out::Num(0.0);
        }
        self.running.set(true);
        self.ticks.store(0, Ordering::Relaxed);
        let out = self.call(host).unwrap_or_else(|e| {
            eprintln!("lumen script {}: {e}", self.name);
            Out::Num(0.0)
        });
        self.running.set(false);
        *self.last.borrow_mut() = Some((Instant::now(), out.clone()));
        out
    }

    fn call(&self, host: &dyn Host) -> mlua::Result<Out> {
        let lua = &self.lua;
        lua.scope(|scope| {
            let g = lua.globals();
            g.set("__name", self.name.as_str())?;
            g.set("__var", scope.create_function(|_, n: String| Ok(host.variable(&n)))?)?;
            g.set("__replace", scope.create_function(|_, s: String| Ok(host.replace(&s)))?)?;
            g.set("__num", scope.create_function(|_, n: String| Ok(host.number(&n)))?)?;
            g.set("__text", scope.create_function(|_, n: String| Ok(host.text(&n)))?)?;
            g.set("__opt", scope.create_function(|_, n: String| Ok(self.options.get(&n).map(|v| host.replace(v))))?)?;
            if !self.inited.replace(true) {
                if let Ok(f) = g.get::<mlua::Function>("Initialize") {
                    f.call::<()>(())?;
                }
            }
            let Ok(update) = g.get::<mlua::Function>("Update") else { return Ok(Out::Num(0.0)) };
            Ok(match update.call::<Value>(())? {
                Value::Integer(n) => Out::Num(n as f64),
                Value::Number(n) => Out::Num(n),
                Value::String(s) => Out::Text(s.to_string_lossy().to_string()),
                _ => Out::Num(0.0),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl Host for Fake {
        fn variable(&self, n: &str) -> Option<String> {
            (n == "Name").then(|| "Lumen".to_string())
        }
        fn replace(&self, t: &str) -> String {
            t.replace("#Name#", "Lumen")
        }
        fn number(&self, m: &str) -> Option<f64> {
            (m == "Cpu").then_some(42.0)
        }
        fn text(&self, m: &str) -> Option<String> {
            (m == "Cpu").then(|| "42%".to_string())
        }
    }

    fn section(pairs: &[(&str, &str)]) -> Section {
        Section { name: "S".into(), entries: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    #[test]
    fn update_reads_skin_and_options() {
        let src = r#"
            function Initialize() base = tonumber(SELF:GetOption("Base", "0")) end
            function Update()
                local cpu = SKIN:GetMeasure("Cpu")
                if SKIN:GetMeasure("Nope") ~= nil then return -1 end
                return cpu:GetValue() + base + #SKIN:GetVariable("Name") + #SKIN:GetVariable("Missing", "ab")
            end"#;
        let s = Script::new("t", src, section(&[("Base", "100")])).unwrap();
        assert_eq!(s.run(&Fake), Out::Num(42.0 + 100.0 + 5.0 + 2.0));
    }

    #[test]
    fn update_can_return_text() {
        let s = Script::new("t", r##"function Update() return SKIN:GetMeasure("Cpu"):GetStringValue() .. SKIN:ReplaceVariables("#Name#") end"##, section(&[])).unwrap();
        assert_eq!(s.run(&Fake), Out::Text("42%Lumen".into()));
    }

    #[test]
    fn sandbox_blocks_files_processes_and_runaway_loops() {
        let s = Script::new("t", "function Update() return (io == nil and os.execute == nil and dofile == nil) and 1 or 0 end", section(&[])).unwrap();
        assert_eq!(s.run(&Fake), Out::Num(1.0));
        let spin = Script::new("t", "function Update() while true do end end", section(&[])).unwrap();
        assert_eq!(spin.run(&Fake), Out::Num(0.0));
        assert!(Script::new("t", "this is not lua", section(&[])).is_err());
    }
}
