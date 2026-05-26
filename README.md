# Codex Proxy RS

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024-orange" alt="Rust">
  <img src="https://img.shields.io/badge/License-MIT-green" alt="License">
  <img src="https://img.shields.io/badge/Tokio-Async-blue" alt="Tokio">
</p>

<p align="center">
  <b>让 Codex 使用任意 LLM — Rust 高性能版</b>
</p>

<p align="center">
  <a href="#快速开始">快速开始</a> •
  <a href="#配置">配置</a> •
  <a href="#技术架构">技术架构</a> •
  <a href="#项目结构">项目结构</a>
</p>

---

## 项目亮点

- **高性能** — Rust + Tokio 异步运行时，零成本抽象
- **协议转换** — OpenAI Responses API ↔ Chat Completions API 双向转换
- **思维链持久化** — Per-session JSONL 存储，append-only 写入，崩溃安全
- **会话追踪** — 基于 `previous_response_id` 的自动会话关联
- **流式传输** — 完整 SSE 流式支持，含 reasoning_content 透传
- **工具调用** — 完整的 function calling / tool use 支持

## 快速开始

### 1. 编译

```bash
git clone git@github.com:Linktime/codex-proxy-rs.git
cd codex-proxy-rs
cargo build --release
```

### 2. 配置

```bash
cp .env.example .env
```

编辑 `.env`：

```env
UPSTREAM_BASE_URL=https://api.deepseek.com
HOST=127.0.0.1
PORT=9090
REASONING_STORE_DIR=./data/reasoning_store
REASONING_STORE_TTL_DAYS=7
```

### 3. 启动

```bash
cargo run --release
```

输出：`proxy http://127.0.0.1:9090 -> https://api.deepseek.com`

### 4. 配置 Codex

编辑 `~/.codex/config.toml`：

```toml
model = "gpt-5.4"
model_provider = "deepseek"
sandbox_mode = "danger-full-access"

[model_providers.deepseek]
name = "DeepSeek"
base_url = "http://127.0.0.1:9090/v1"
env_key = "DEEPSEEK_API_KEY"
wire_api = "responses"
```

设置 API Key 环境变量：

```bash
export DEEPSEEK_API_KEY="sk-xxxxxxxxxxxx"
```

启动 Codex。

## 配置

### 环境变量

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `UPSTREAM_BASE_URL` | `https://api.deepseek.com` | 上游 Chat Completions API 地址 |
| `HOST` | `127.0.0.1` | 监听地址 |
| `PORT` | `9090` | 监听端口 |
| `REASONING_STORE_DIR` | `./data/reasoning_store` | Reasoning 存储目录 |
| `REASONING_STORE_TTL_DAYS` | `7` | 会话自动清理天数（0 = 禁用） |

### 模型映射

代理自动将 Codex 的 GPT 模型名映射为上游模型：

| Codex 模型名 | 映射目标 |
|-------------|---------|
| gpt-5.4 | deepseek-v4-pro |
| gpt-5.4-mini | deepseek-v4-flash |
| gpt-4o | deepseek-v4-pro |
| gpt-4o-mini | deepseek-v4-flash |
| gpt-*（其他） | deepseek-v4-pro |
| 其他 | 原样透传 |

### 切换上游

**智谱 GLM：**

```env
UPSTREAM_BASE_URL=https://open.bigmodel.cn/api/paas/v4
```

**任何 OpenAI 兼容 API：**

```env
UPSTREAM_BASE_URL=https://your-api-endpoint/v1
```

## 技术架构

### 核心职责

```
Codex Desktop                    Upstream LLM
    │                                │
    │  Responses API (SSE)           │  Chat Completions API (SSE)
    │                                │
    └──────────┬─────────────────────┘
               │
         codex-proxy-rs
               │
    ┌──────────┼──────────┐
    │          │          │
  请求转换  响应转换   思维链存储
```

1. **请求转换** — Responses API 的 `input`（含 message / function_call / function_call_output）转为 Chat Completions 的 `messages`，处理 assistant 消息与 tool_calls 的合并逻辑
2. **响应转换** — Chat Completions 流式 SSE 转为 Responses API 事件序列（response.created → output_text.delta → response.completed）
3. **思维链存储** — 提取 `reasoning_content`，以 per-session JSONL 追加写入，在后续请求中按 hash 或 tool_call_id 恢复
4. **会话追踪** — 通过 `previous_response_id` 链式关联同一会话的多轮 reasoning

### Reasoning 存储设计

```
data/reasoning_store/
├── meta.json                    # response_id → session_id 映射 + 会话元信息
└── sessions/
    ├── a1b2c3d4.jsonl           # 每会话一个 JSONL 文件
    └── e5f6g7h8.jsonl
```

- **JSONL** — append-only 写入，O(1) 追加，崩溃安全（最多丢最后一行）
- **meta.json** — 维护 `response_map`（resp_id → session_id）和 `sessions`（会话摘要）
- **per-session 隔离** — 不同 Codex 会话的 reasoning 互不干扰，支持按会话清理

## 项目结构

```
src/
├── main.rs              # 入口：加载配置、启动 Axum 服务
├── config.rs            # 环境变量加载、模型映射
├── models.rs            # 请求/响应数据类型定义
├── converter.rs         # Responses API ↔ Chat Completions 格式转换
├── reasoning_store.rs   # JSONL 思维链存储 + 会话追踪
├── routes.rs            # Axum 路由处理（流式/非流式）
├── sse.rs               # SSE 事件格式化工具
└── lib.rs               # 模块声明
```

## 许可证

MIT License — 详见 [LICENSE](LICENSE)
