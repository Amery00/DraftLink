# `draftlink-server` —— 协同服务端（库 + 真实进程）

本 crate 有两个形态，**它们不是重复的**：

| 形态 | 是什么 | 用在哪 |
|---|---|---|
| **库**（`src/lib.rs` / `registry` / `storage`） | 房间、持久化审计流、多房间目录与空闲回收、真实 TCP 帧处理 | 被服务端进程使用；也被测试用来在**同进程**里起一根线 |
| **进程**（`src/bin/draftlink-server.rs`） | 一个真的能起的服务端进程：命令行 → 自述 → 常驻服务 | 三人协同、长跑、跨机器部署（B4） |

为什么必须有**进程**这一形态：同进程里的一根线程验证不了跨进程序列化、真实启动
（端口由服务端自己报出来）与**进程崩溃恢复**（`kill` 之后用同一数据目录重启）。
没有它，"三人 1 小时压测"（B1 / IT7）在物理上也无法进行 —— 没人能起一个服务端
让三个客户端连上去。背景见 [`known-gaps.md`](../../docs/process/known-gaps.md) 的 **G-42**。

## 起一个服务端

```bash
# 1) 构建（在仓库根执行；工具链由 rust-toolchain.toml 固定）
cargo build -p draftlink-server --bin draftlink-server

# 2) 起服务（数据目录必填；端口交给内核分配，真实端口从 stdout 的 listening= 读）
cargo run -p draftlink-server -- --dir ./run/rooms --bind 127.0.0.1:0
```

启动后 stdout 会逐行打印自述（**每行立刻 flush** —— 调用方靠 `listening=` 拿端口，
它躺在缓冲里等进程退出就等于让人靠 sleep 猜）：

```text
draftlink-server 0.1.0（协议 0.3.0）
data_dir=D:\dsh\workspace\DraftLink\run\rooms
eviction=enabled(idle_steps=32)
max_rooms=64
known_rooms=0
listening=127.0.0.1:54321
```

`evicted` / `loaded_rooms` 这类运行期数字用 `--heartbeat-seconds` 打开（默认关）：

```bash
cargo run -p draftlink-server -- --dir ./run/rooms --heartbeat-seconds 30
# heartbeat step=812 known_rooms=3 loaded_rooms=1 evicted=2
```

心跳不是装饰：这类服务的失效形态是"**什么都没发生**"（进程还在、端口还开着、
但服务循环已经死掉），一行周期自述让"日志停在哪一行"变成可判断的信号。

## 参数

| 参数 | 默认 | 说明 |
|---|---|---|
| `--dir <路径>` | **必填** | 房间数据目录（不存在则创建）。每个房间一个 `room-NNNNNN/`，内含 `ops.ndjson` 与 `room.json` |
| `--bind <地址>` | `127.0.0.1:0` | 监听地址；`0` 端口 = 让内核分配。见下面的回环纪律 |
| `--max-rooms <N>` | `64` | 同目录最多多少个房间（回收不是"不设上限"的替代品） |
| `--idle-steps <N>` | `32` | 空闲多少个**逻辑步**之后放掉房间；**`0` = 全部常驻**（0 是有意义的取值，不会被默认值顶掉） |
| `--heartbeat-seconds <N>` | `0`（不打） | 每 N 秒打印一行存活自述 |
| `--allow-non-loopback` | 关 | 允许绑非回环地址。**本版本无认证授权**，见下 |
| `--help` | — | 用法 |

不认识的参数、缺取值的参数、缺 `--dir` 一律**报错退出（退出码 2）**，而不是用默认值
兜底 —— 静默忽略会让"我明明写了 `--dir` 却用了别的目录"以听起来合理的方式发生。
退出码：`2` 用法错误 / `3` 拒绝绑非回环 / `4` 打开目录或绑定端口失败。

## 回环纪律（G-52）

帧里只有客户端**自报**的 `room_id` 与 `actor`：没有身份凭证、没有房间权限检查。
绑 `0.0.0.0` 等于把一个**无认证的写入端口**暴露给整个网络。因此：

- 默认**拒绝**绑非回环地址，而且这条检查发生在**打开数据目录与绑定端口之前**
  （判据断言：被拒时那个数据目录**不该存在** —— "先拒绝"与"拒完才发现已经动过手"是两回事）；
- `--allow-non-loopback` 存在，但必须**显式写出来**，且会额外往 stderr 打一行风险提示；
  跨机器部署（B4 私有化交付）才该用它，用之前得先有权限模型或明确的内网假设。

## 判据在哪

| 判据 | 命令 | 覆盖 |
|---|---|---|
| L1（参数与纪律，9 条） | `cargo test -p draftlink-server --bin draftlink-server` | 默认值、`--idle-steps 0` 的语义、未知参数报错、`--help` 不是错误、回环判定按**解析后的地址**（IPv4/IPv6/主机名三种形态） |
| 进程级（6 条） | `cargo test -p draftlink-server --test server_process` | 起真进程 → 三客户端过 TCP 协同 → `kill` → 同目录重启 → 指纹逐字节相同；被拒的启动不留痕迹；用法错误不起服务；启动自述如实；心跳真的打出来；**`--idle-steps` 真的接到行为上**（空闲房间被放掉、且重连后状态逐字节重建 —— 只断言"被回收了"会奖励一种把历史丢掉的实现） |
| 触发式（真实墙钟长跑） | `DRAFTLINK_L5_SECONDS=3600 cargo test -p draftlink-server --test networked_long_run -- --ignored --nocapture` | 三人 1 小时零阻塞零丢失（默认不进门禁，见 `networked_long_run.rs` 的说明） |

进程级那组测试里凡"应当被拒绝"的启动都带**超时**：如果守卫失效，子进程会一直服务下去，
没有超时的门禁会挂死 —— 而挂死的门禁等于没有门禁。

## 仍未做（登记在案，不是遗漏）

- **认证与授权**（[`known-gaps.md`](../../docs/process/known-gaps.md) 的 G-52）：随 WS2-04 角色模型一起做；
- **多副本**（同一房间多实例）：尚未需要；
- **空闲回收按逻辑步而不是墙钟**：这是**刻意的**（判据因此确定、不 flaky），
  代价是"没有请求就没有回收"—— 真实负载下正好（见 `registry` 的说明）；
- **把需要自托管 GPU runner 的长跑拆成独立 workflow**（G-66）：属 B2，与 GPU runner 一起做。
