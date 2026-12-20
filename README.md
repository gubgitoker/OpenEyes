# OpenEyes

> **开源实时看屏幕引擎** — 纯 Rust、零依赖、单二进制的桌面视觉智能体决策层。

给 AI 装上一双"眼睛"：自动截取屏幕、送多模态模型理解、把结果转成结构化动作。可独立运行，也可作为原生模块嵌入 Agentic OS。

## 为什么做这个

OpenAI 的 Skydive 能实时操作电脑，但闭源、锁自家模型、$100/月起、无 API。开源平替（DeskDive / Freefall / OpenSkydive / OpenSky）各有侧重但没有统一的纯 Rust 决策层。OpenEyes 把四家的核心机制整合成一个**零依赖、可嵌入、模型只出 JSON** 的引擎。

## 设计硬规则

- **纯 Rust std，零第三方 crate** — `cargo build` 不需要联网拉依赖
- **模型只输出 JSON** — 引擎不生成 Rust/Python 代码，只解析结构化动作
- **无 Python 调度** — 主流程全在 Rust
- **密钥不落库** — API key 只读环境变量 `AOS_VISION_KEY`， never written to disk

## 整合的机制

| 来源 | 机制 | 实现位置 |
|---|---|---|
| Freefall | 即时命令短路（不调模型）+ 逐行命令 + 安全门控 | `engine.rs` `shortcut/parse/gate` |
| OpenSkydive | 双脑（规划/决策分离）+ 指令版本 + 中断重观察 | `engine.rs` `plan/decide/reobserve` |
| DeskDive | 物理接管暂停 + 高危确认 + 五角色路由 | `engine.rs` `takeover/confirm/route_role` |
| OpenSky | 浏览器快捷键旁路 | `engine.rs` 内置短路表 |

## 仓库

GitHub：https://github.com/gubgitoker/OpenEyes （公开，Apache-2.0）

## 快速开始

```bash
# 编译（无需联网）
cargo build --release
# 二进制在 target/release/openeyes，单文件约 1MB

# 查看能力
./openeyes status

# 视觉问答（需先跑一个本地多模态端点）
export AOS_VISION_URL=http://127.0.0.1:8080/v1/chat/completions
export AOS_VISION_MODEL=gemma
export AOS_VISION_KEY=你的key   # 可选，仅内存环境变量
./openeyes ask '{"op":"ask","capture":true,"prompt":"现在到哪一步了?"}'

# 决策引擎：即时短路（planner_calls=0，不调模型）
./openeyes engine '{"op":"shortcut","text":"向下滚动"}'

# 决策引擎：混合链路（短路 + 需规划步骤）
./openeyes engine '{"op":"run","steps":[{"text":"向下滚动"},{"verb":"click","target":"外观"}]}'
```

## 接入模型（本地 + 云端厂商）

OpenEyes 只发 OpenAI 兼容的 `/v1/chat/completions` 请求（multimodal image_url）。本地与云端都支持：

- **llama.cpp server** — `llama-server -m qwen2.5-vl-Q4.gguf --port 8080`
- **Ollama** — `ollama serve`，端点 `http://127.0.0.1:11434/v1/chat/completions`
- **云端厂商** — OpenAI / 通义 / 智谱 / DeepSeek / Moonshot 等，`https://` 端点走系统自带 curl 的 TLS 通道（v1.1.0+）

> v1.1.0 起云端 `https://` 不再降级：通过系统 curl 打通 TLS（Win10+ / Linux 普遍自带），零第三方 crate 依赖。密钥从 `AOS_VISION_KEY` 或 `api_key` 参数读取，经 stdin 传给 curl，不落盘、不进命令行。
>
> ```bash
> export AOS_VISION_URL="https://api.openai.com/v1/chat/completions"
> export AOS_VISION_MODEL="gpt-4o-mini"
> export AOS_VISION_KEY="sk-..."
> openeyes ask --prompt "描述屏幕"
> ```
>
> 仅支持 Windows / Linux 两大桌面平台（不做 macOS）。

## 嵌入 Agentic OS

OpenEyes 的 `src/` 全部是纯 std 模块，可原样复制进任何 Rust 项目：

```rust
use openeyes::{engine, screen, vision};
let r = engine::call(&json::parse(r#"{"op":"shortcut","text":"保存"}"#).unwrap());
```

在 Agentic OS 中已注册为原生工具：`openeyes.capture / openeyes.ask / openeyes.decide`。

## CLI 命令

| 命令 | 说明 |
|---|---|
| `status` | 能力状态（截屏后端、视觉端点、引擎版本） |
| `capture '<json>'` | 截图 / 轮询（op=capture/watch/status） |
| `ask '<json>'` | 视觉问答（capture=true 先截图，或传 image） |
| `engine '<json>'` | 决策引擎 14 个 op |
| `serve` | stdio JSON 服务，每行 `{"mod":"...","args":{...}}` |

## 引擎 op 一览

`status / shortcut / parse / plan / decide / observe / reobserve / gate / confirm / takeover / resume / step / run / reset`

## 环境变量

| 变量 | 说明 |
|---|---|
| `AOS_VISION_URL` | OpenAI 兼容端点，默认 `http://127.0.0.1:8080/v1/chat/completions` |
| `AOS_VISION_MODEL` | 模型名，默认 `gemma` |
| `AOS_VISION_KEY` | 可选 API key，仅内存，**不写盘** |

## 测试

```bash
cargo test
# 24 passed（引擎 8 + JSON + HTTP/SSRF + HTTPS/curl 通道 + 截屏降级 + 视觉解析）
```

## 边界与诚实说明

- **键鼠执行**：本引擎只产出结构化动作（JSON），不直接注入键鼠。真实执行走桥接/插件外挂，保持内核纯 std。这是有意设计，不是缺失。
- **实时视频流**：Skydive 的 30FPS 云端视频流未开放。OpenEyes 用 `screen.watch` 截图轮询 + 帧版本号关联，适合慢节奏操作（雕刻建模、软件设置）；不适合毫秒级游戏/网页操作。
- **双脑模型**：规划/决策两个模型由调用方提供（通过 OpenAI 兼容端点），引擎本身只做协议与状态管理。

## 协议

Apache-2.0 © OpenEyes contributors
