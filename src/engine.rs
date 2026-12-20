//! OpenEyes 决策引擎（v1.1.0）
//!
//! 纯 std、零依赖。把四类桌面智能体的核心机制整合成一个可嵌入的状态机：
//!   - Freefall       : 即时命令短路（不调模型）+ 逐行命令解析 + 安全门控
//!   - OpenSkydive    : 双脑（规划/决策分离）+ 指令版本 + 中断后重观察
//!   - DeskDive       : 物理接管暂停 + 高危操作确认 + 五角色路由
//!   - OpenSky        : 浏览器快捷键旁路
//!
//! 设计硬规则：模型只输出 JSON；引擎本身不发起模型调用（由 vision 模块负责），
//! 只做协议解析、状态管理、风险判定与动作路由。所有键鼠执行走桥接层外挂。

use crate::json::{self, Json};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

// ---------- 构造辅助 ----------
fn s(x: &str) -> Json { Json::Str(x.to_string()) }
fn b(x: bool) -> Json { Json::Bool(x) }
fn n(x: i64) -> Json { Json::Num(x as f64) }
fn obj(pairs: Vec<(&str, Json)>) -> Json {
    let mut m = BTreeMap::new();
    for (k, v) in pairs { m.insert(k.to_string(), v); }
    Json::Obj(m)
}
fn arr(v: Vec<Json>) -> Json { Json::Arr(v) }
fn sarr(v: &[&str]) -> Json { arr(v.iter().map(|x| s(x)).collect()) }

// ---------- 风险级别 ----------
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Risk { Read = 0, Navigate = 1, Write = 2, Dangerous = 3 }

impl Risk {
    fn as_str(self) -> &'static str {
        match self { Risk::Read => "read", Risk::Navigate => "navigate", Risk::Write => "write", Risk::Dangerous => "dangerous" }
    }
}

/// 动词 → 风险分级（DeskDive 高危确认 + Freefall 门控的基础）
fn verb_risk(verb: &str) -> Risk {
    match verb {
        "screenshot" | "capture" | "watch" | "ask" | "read" | "locate" => Risk::Read,
        "click" | "scroll" | "press" | "key" | "focus" | "navigate" | "hotkey" | "switch" => Risk::Navigate,
        "type" | "input" | "write" | "fill" | "upload" => Risk::Write,
        "send" | "delete" | "submit" | "pay" | "format" | "confirm_buy" => Risk::Dangerous,
        _ => Risk::Navigate,
    }
}

// ---------- 内置即时短路表（Freefall instant + OpenSky 浏览器旁路）----------
/// 每条: (触发短语, 动作 JSON dump)。命中即返回，不调用视觉模型。
fn builtin_shortcuts() -> Vec<(&'static str, &'static str)> {
    vec![
        ("向下滚动",  r#"{"verb":"scroll","args":{"direction":"down"}}"#),
        ("往上滚动",  r#"{"verb":"scroll","args":{"direction":"up"}}"#),
        ("往下滚",    r#"{"verb":"scroll","args":{"direction":"down"}}"#),
        ("截图",      r#"{"verb":"capture","args":{}}"#),
        ("截个图",    r#"{"verb":"capture","args":{}}"#),
        ("看屏幕",    r#"{"verb":"capture","args":{}}"#),
        ("回车",      r#"{"verb":"key","args":{"key":"Enter"}}"#),
        ("按回车",    r#"{"verb":"key","args":{"key":"Enter"}}"#),
        ("撤销",      r#"{"verb":"hotkey","args":{"combo":"Ctrl+Z"}}"#),
        ("复制",      r#"{"verb":"hotkey","args":{"combo":"Ctrl+C"}}"#),
        ("粘贴",      r#"{"verb":"hotkey","args":{"combo":"Ctrl+V"}}"#),
        ("保存",      r#"{"verb":"hotkey","args":{"combo":"Ctrl+S"}}"#),
        ("切换窗口",  r#"{"verb":"switch","args":{}}"#),
        ("暂停",      r#"{"verb":"takeover","args":{}}"#),
        // OpenSky 浏览器快捷键旁路
        ("新标签页",  r#"{"verb":"hotkey","args":{"combo":"Ctrl+T"}}"#),
        ("刷新页面",  r#"{"verb":"hotkey","args":{"combo":"Ctrl+R"}}"#),
        ("地址栏",    r#"{"verb":"hotkey","args":{"combo":"Ctrl+L"}}"#),
    ]
}

// ---------- 五角色路由（DeskDive 角色路由思想）----------
fn route_role(verb: &str) -> &'static str {
    match verb {
        "capture" | "watch" | "read" | "locate" | "ask" => "observer",     // 观察
        "click" | "scroll" | "key" | "hotkey" | "press" => "executor",     // 执行
        "type" | "input" | "write" | "fill" | "upload" => "typist",        // 录入
        "send" | "delete" | "submit" | "pay" | "format" => "guard",        // 审核
        _ => "planner",                                                     // 规划
    }
}

// ---------- 引擎状态 ----------
#[derive(Debug)]
pub struct Engine {
    version: u64,             // OpenSkydive 指令版本
    frame_seq: u64,           // 观察帧序号
    frame_version: u64,       // 画面版本（动作所依据的画面）
    pending: Option<String>,  // 待确认的高危动作
    takeover: bool,           // DeskDive 物理接管暂停
    stop: bool,               // 会话终止
    plan: Vec<Json>,          // 当前操作计划（与进度分离）
    done: Vec<Json>,          // 已生效步骤（中断后保留）
    history: Vec<Json>,       // 执行历史
}

impl Engine {
    fn new() -> Self {
        Engine { version: 0, frame_seq: 0, frame_version: 0, pending: None,
                 takeover: false, stop: false, plan: vec![], done: vec![], history: vec![] }
    }

    fn status(&self) -> Json {
        obj(vec![
            ("engine", s("OpenEyes")),
            ("version", s("1.1.0")),
            ("instruction_version", n(self.version as i64)),
            ("frame_seq", n(self.frame_seq as i64)),
            ("frame_version", n(self.frame_version as i64)),
            ("pending", match &self.pending { Some(p) => s(p), None => Json::Null }),
            ("takeover", b(self.takeover)),
            ("stop", b(self.stop)),
            ("plan_len", n(self.plan.len() as i64)),
            ("done_len", n(self.done.len() as i64)),
            ("shortcuts", n(builtin_shortcuts().len() as i64)),
            ("roles", sarr(&["observer", "executor", "typist", "guard", "planner"])),
        ])
    }

    /// 即时短路：命中固定短语直接出动作，planner_calls = 0
    fn shortcut(&self, text: &str) -> Json {
        let t = text.trim();
        for (pat, act) in builtin_shortcuts() {
            if t.contains(pat) {
                let a = json::parse(act).unwrap_or(Json::Null);
                let risk = verb_risk(a.get("verb").and_then(|v| v.as_str()).unwrap_or(""));
                return obj(vec![
                    ("hit", b(true)), ("pattern", s(pat)), ("action", a),
                    ("risk", s(risk.as_str())), ("planner_calls", n(0)),
                    ("role", s(route_role(pat))),
                ]);
            }
        }
        obj(vec![("hit", b(false)), ("text", s(text)), ("planner_calls", n(0))])
    }

    /// 逐行命令解析：自然语言 → 结构化动作（Freefall parse_line）
    fn parse(&self, line: &str) -> Json {
        let mut actions = vec![];
        // 按中文分句符切分，逐句解析
        for seg in line.split(|c: char| c == '；' || c == ';' || c == '，' || c == ',' || c == '。') {
            let seg = seg.trim();
            if seg.is_empty() { continue; }
            if let Some(hit) = self.shortcut(seg).get("hit").and_then(|v| v.as_bool()) {
                if hit {
                    let a = self.shortcut(seg).get("action").cloned().unwrap_or(Json::Null);
                    let verb = a.get("verb").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    actions.push(obj(vec![
                        ("verb", s(&verb)),
                        ("target", s(extract_target(seg).unwrap_or(""))),
                        ("risk", s(verb_risk(&verb).as_str())),
                        ("role", s(route_role(&verb))),
                        ("shortcut", b(true)),
                    ]));
                    continue;
                }
            }
            // 未命中短路：保守解析为定位点击（需模型视觉，planner_calls=1）
            let verb = if seg.starts_with("点") || seg.starts_with("点击") { "click" }
                       else if seg.starts_with("输入") || seg.starts_with("填") { "type" }
                       else if seg.starts_with("滚") { "scroll" }
                       else { "click" };
            actions.push(obj(vec![
                ("verb", s(verb)),
                ("target", s(extract_target(seg).unwrap_or(seg))),
                ("risk", s(verb_risk(verb).as_str())),
                ("role", s(route_role(verb))),
                ("shortcut", b(false)),
                ("needs_vision", b(true)),
            ]));
        }
        let count = actions.len() as i64;
        obj(vec![("line", s(line)), ("actions", arr(actions)), ("count", n(count))])
    }

    /// 双脑之规划脑：把动作列表编成带版本的计划（OpenSkydive 进度/计划分离）
    fn plan(&mut self, actions: &[Json]) -> Json {
        self.version += 1;
        self.plan = actions.to_vec();
        let steps: Vec<Json> = self.plan.iter().enumerate().map(|(i, a)| {
            obj(vec![
                ("idx", n(i as i64)),
                ("action", a.clone()),
                ("base_frame", n(self.frame_version as i64)),
                ("version", n(self.version as i64)),
            ])
        }).collect();
        obj(vec![
            ("instruction_version", n(self.version as i64)),
            ("steps", arr(steps)),
            ("note", s("规划脑输出：策划与进度分离，用户改口只更新剩余计划")),
        ])
    }

    /// 双脑之决策脑：独立复核目标位置，与规划脑并行（OpenSkydive 双脑）
    /// 输入两个候选坐标，冲突则拦截（不作弊、独立判断）
    fn decide(&self, planner_xy: (i64, i64), decision_xy: (i64, i64), tol: i64) -> Json {
        let dx = (planner_xy.0 - decision_xy.0).abs();
        let dy = (planner_xy.1 - decision_xy.1).abs();
        let conflict = dx > tol || dy > tol;
        obj(vec![
            ("planner", arr(vec![n(planner_xy.0), n(planner_xy.1)])),
            ("decision", arr(vec![n(decision_xy.0), n(decision_xy.1)])),
            ("delta", arr(vec![n(dx), n(dy)])),
            ("tolerance", n(tol)),
            ("conflict", b(conflict)),
            ("verdict", s(if conflict { "cancel_click" } else { "proceed" })),
        ])
    }

    /// 观察循环：推进帧序号与画面版本（Skydive 实时流思想 + 动作关联画面版本）
    fn observe(&mut self, args: &Json) -> Json {
        let count = args.get("count").and_then(|v| v.as_f64()).unwrap_or(1.0) as u64;
        let mut frames = vec![];
        for _ in 0..count {
            self.frame_seq += 1;
            self.frame_version += 1;
            frames.push(obj(vec![
                ("seq", n(self.frame_seq as i64)),
                ("frame_version", n(self.frame_version as i64)),
            ]));
        }
        obj(vec![
            ("frames", arr(frames)),
            ("frame_seq", n(self.frame_seq as i64)),
            ("frame_version", n(self.frame_version as i64)),
            ("note", s("动作关联 frame_version；界面变化后旧坐标失效需重观察")),
        ])
    }

    /// 中断后重观察：用户改口 / 物理接管后，确认哪些动作已生效（OpenSkydive）
    fn reobserve(&mut self) -> Json {
        self.frame_version += 1;
        let kept = self.done.len();
        obj(vec![
            ("reobserved", b(true)),
            ("frame_version", n(self.frame_version as i64)),
            ("kept_done_steps", n(kept as i64)),
            ("gone_steps", n(self.plan.len() as i64)),
            ("note", s("已生效步骤保留，未执行计划作废，按新指令重新规划")),
        ])
    }

    /// 安全门控（DeskDive 高危确认 + Freefall gate）
    fn gate(&mut self, verb: &str, confirmed: bool) -> Json {
        let risk = verb_risk(verb);
        if risk == Risk::Dangerous && !confirmed {
            self.pending = Some(verb.to_string());
            return obj(vec![
                ("allowed", b(false)), ("risk", s(risk.as_str())),
                ("pending", s(verb)), ("need_confirm", b(true)),
                ("role", s("guard")),
            ]);
        }
        self.pending = None;
        obj(vec![
            ("allowed", b(true)), ("risk", s(risk.as_str())),
            ("need_confirm", b(false)), ("role", s(route_role(verb))),
        ])
    }

    /// 确认待处理的高危动作
    fn confirm(&mut self, yes: bool) -> Json {
        let p = self.pending.take();
        if yes {
            if let Some(ref v) = p { self.done.push(obj(vec![("verb", s(v)), ("confirmed", b(true))])); }
        }
        obj(vec![("confirmed", b(yes)), ("action", match p { Some(v) => s(&v), None => Json::Null })])
    }

    /// 物理接管暂停（DeskDive）：用户移动鼠标即暂停，stop 结束会话
    fn takeover(&mut self, stop: bool) -> Json {
        self.takeover = true;
        self.stop = stop;
        obj(vec![("takeover", b(true)), ("stop", b(stop)), ("paused", b(!stop))])
    }

    fn resume(&mut self) -> Json {
        self.takeover = false;
        let re = self.reobserve();
        obj(vec![("takeover", b(false)), ("resumed", b(true)), ("reobserve", re)])
    }

    /// 推进单步执行：过门控 → 记录已生效 → 从计划移除
    fn step(&mut self, action: &Json) -> Json {
        if self.takeover || self.stop {
            return obj(vec![("executed", b(false)), ("reason", s("takeover_or_stop")), ("reobserve_needed", b(true))]);
        }
        let verb = action.get("verb").and_then(|v| v.as_str()).unwrap_or("");
        let risk = verb_risk(verb);
        if risk == Risk::Dangerous {
            return obj(vec![("executed", b(false)), ("reason", s("needs_confirm")), ("risk", s(risk.as_str()))]);
        }
        self.done.push(action.clone());
        if !self.plan.is_empty() { self.plan.remove(0); }
        obj(vec![
            ("executed", b(true)), ("verb", s(verb)),
            ("risk", s(risk.as_str())), ("role", s(route_role(verb))),
            ("base_frame", n(self.frame_version as i64)),
            ("remaining", n(self.plan.len() as i64)),
        ])
    }

    /// run：一次进程内把整条链路串起来演示（短路→门控→计划→执行），
    /// 便于 CLI 单进程验收，也体现"模型只出 JSON"：steps 全部是 JSON 动作。
    fn run(&mut self, args: &Json) -> Json {
        let steps = args.get("steps").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
        let mut planner_calls = 0i64;
        let mut results = vec![];
        // 先走短路预处理，命中即可省掉规划
        let mut effective: Vec<Json> = vec![];
        for st in &steps {
            let verb = st.get("verb").and_then(|v| v.as_str()).unwrap_or("");
            if verb.is_empty() {
                if let Some(txt) = st.get("text").and_then(|v| v.as_str()) {
                    let sh = self.shortcut(txt);
                    if sh.get("hit").and_then(|v| v.as_bool()) == Some(true) {
                        effective.push(sh.get("action").cloned().unwrap());
                        continue;
                    }
                }
            }
            planner_calls += 1;
            effective.push(st.clone());
        }
        let plan = self.plan(&effective);
        for a in &effective {
            let r = self.step(a);
            results.push(r);
        }
        obj(vec![
            ("instruction_version", n(self.version as i64)),
            ("planner_calls", n(planner_calls)),
            ("shortcut_saved", n((steps.len() as i64) - planner_calls)),
            ("results", arr(results)),
            ("plan", plan),
        ])
    }
}

/// 从中文句子里抽出目标（引号内优先，否则取动词后片段）
fn extract_target(text: &str) -> Option<&str> {
    if let Some(a) = text.find('"') {
        if let Some(z) = text[a + 1..].find('"') { return Some(&text[a + 1..a + 1 + z]); }
    }
    if let Some(a) = text.find('「') {
        if let Some(z) = text.find('」') { return Some(&text[a + '「'.len_utf8()..z]); }
    }
    let verbs = ["点击", "点", "输入", "填", "滚动", "定位", "打开", "选择"];
    for v in verbs {
        if let Some(p) = text.find(v) {
            let rest = text[p + v.len()..].trim();
            if !rest.is_empty() { return Some(rest); }
        }
    }
    None
}

// ---------- 全局单例（进程内状态；嵌入 OS 时可换成实例注入）----------
static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();
fn engine() -> &'static Mutex<Engine> { ENGINE.get_or_init(|| Mutex::new(Engine::new())) }

/// 统一入口：op ∈ status/shortcut/parse/plan/decide/observe/reobserve/gate/confirm/takeover/resume/step/run/reset
pub fn call(args: &Json) -> Json {
    let op = args.str_or("op", "status");
    let mut e = match engine().lock() { Ok(g) => g, Err(_) => return obj(vec![("ok", b(false)), ("error", s("lock_poisoned"))]) };
    let result = match op {
        "status" => e.status(),
        "shortcut" => e.shortcut(args.str_or("text", "")),
        "parse" => e.parse(args.str_or("line", "")),
        "plan" => {
            let acts = args.get("actions").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
            e.plan(&acts)
        },
        "decide" => {
            let pj = args.get("planner").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
            let dj = args.get("decision").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
            let tol = args.get("tolerance").and_then(|v| v.as_f64()).unwrap_or(40.0) as i64;
            let px = pj.get(0).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            let py = pj.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            let dx = dj.get(0).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            let dy = dj.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            e.decide((px, py), (dx, dy), tol)
        },
        "observe" => e.observe(args),
        "reobserve" => e.reobserve(),
        "gate" => e.gate(args.str_or("verb", ""), args.get("confirmed").and_then(|v| v.as_bool()).unwrap_or(false)),
        "confirm" => e.confirm(args.get("yes").and_then(|v| v.as_bool()).unwrap_or(false)),
        "takeover" => e.takeover(args.get("stop").and_then(|v| v.as_bool()).unwrap_or(false)),
        "resume" => e.resume(),
        "step" => {
            let a = args.get("action").cloned().unwrap_or(Json::Null);
            e.step(&a)
        },
        "run" => e.run(args),
        "reset" => { *e = Engine::new(); e.status() },
        other => obj(vec![("ok", b(false)), ("error", s(&format!("未知 op: {}", other)))]),
    };
    // 统一包一层成功标记（不改变结果结构，附加字段）
    match result {
        Json::Obj(mut m) => { m.insert("ok".into(), b(true)); Json::Obj(m) },
        other => obj(vec![("ok", b(true)), ("result", other)]),
    }
}

pub fn status() -> Json { call(&obj(vec![("op", s("status"))])) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_hit_no_planner() {
        let r = call(&obj(vec![("op", s("shortcut")), ("text", s("向下滚动"))]));
        assert_eq!(r.get("hit").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(r.get("planner_calls").and_then(|v| v.as_f64()), Some(0.0));
        assert_eq!(r.get("action").and_then(|v| v.get("verb")).and_then(|v| v.as_str()), Some("scroll"));
    }

    #[test]
    fn shortcut_miss() {
        let r = call(&obj(vec![("op", s("shortcut")), ("text", s("帮我把图片调成1920x1080"))]));
        assert_eq!(r.get("hit").and_then(|v| v.as_bool()), Some(false));
    }

    #[test]
    fn parse_multiline() {
        call(&obj(vec![("op", s("reset"))]));
        let r = call(&obj(vec![("op", s("parse")), ("line", s("点击\"外观\"；向下滚动；输入\"abc\""))]));
        assert_eq!(r.get("count").and_then(|v| v.as_f64()), Some(3.0));
    }

    #[test]
    fn gate_dangerous_blocks_then_confirm() {
        call(&obj(vec![("op", s("reset"))]));
        let g = call(&obj(vec![("op", s("gate")), ("verb", s("delete"))]));
        assert_eq!(g.get("allowed").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(g.get("need_confirm").and_then(|v| v.as_bool()), Some(true));
        let g2 = call(&obj(vec![("op", s("gate")), ("verb", s("delete")), ("confirmed", b(true))]));
        assert_eq!(g2.get("allowed").and_then(|v| v.as_bool()), Some(true));
    }

    #[test]
    fn decide_conflict() {
        let ok = call(&obj(vec![("op", s("decide")), ("planner", arr(vec![n(100), n(200)])),
            ("decision", arr(vec![n(105), n(198)])), ("tolerance", n(40))]));
        assert_eq!(ok.get("verdict").and_then(|v| v.as_str()), Some("proceed"));
        let bad = call(&obj(vec![("op", s("decide")), ("planner", arr(vec![n(100), n(200)])),
            ("decision", arr(vec![n(400), n(500)])), ("tolerance", n(40))]));
        assert_eq!(bad.get("verdict").and_then(|v| v.as_str()), Some("cancel_click"));
    }

    #[test]
    fn takeover_blocks_step_and_resume_reobserves() {
        call(&obj(vec![("op", s("reset"))]));
        call(&obj(vec![("op", s("takeover")), ("stop", b(false))]));
        let st = call(&obj(vec![("op", s("step")), ("action", obj(vec![("verb", s("click"))]))]));
        assert_eq!(st.get("executed").and_then(|v| v.as_bool()), Some(false));
        let re = call(&obj(vec![("op", s("resume"))]));
        assert_eq!(re.get("resumed").and_then(|v| v.as_bool()), Some(true));
    }

    #[test]
    fn observe_advances_frame_version() {
        call(&obj(vec![("op", s("reset"))]));
        let o = call(&obj(vec![("op", s("observe")), ("count", n(3))]));
        assert_eq!(o.get("frame_seq").and_then(|v| v.as_f64()), Some(3.0));
        assert_eq!(o.get("frame_version").and_then(|v| v.as_f64()), Some(3.0));
    }

    #[test]
    fn run_shortcut_saves_planner() {
        call(&obj(vec![("op", s("reset"))]));
        let steps = arr(vec![
            obj(vec![("text", s("向下滚动"))]),
            obj(vec![("verb", s("click")), ("target", s("外观"))]),
        ]);
        let r = call(&obj(vec![("op", s("run")), ("steps", steps)]));
        assert_eq!(r.get("planner_calls").and_then(|v| v.as_f64()), Some(1.0));
        assert_eq!(r.get("shortcut_saved").and_then(|v| v.as_f64()), Some(1.0));
    }
}
