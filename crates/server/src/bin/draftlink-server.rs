//! `draftlink-server`：**真实进程**形态的协同服务端。
//!
//! # 为什么需要这个二进制（它关的是哪一条缺口）
//!
//! 在此之前，"服务端"只以两种形式存在：① `crates/server` 的**库**（测试在**同一进程**
//! 里起一个线程跑 `serve_directory`）；② `apps/desktop` 里的**内存骨架** `ShellCluster`
//! （房间、链路、外壳捆在一起，`edit()` 直接调用模拟广播）。
//!
//! 两者都验证不了三件事（见 `known-gaps.md` 的 **G-42**）：
//!
//! 1. **跨进程序列化** —— 客户端把 op 变成字节、另一个**进程**把它解回来；
//! 2. **真实网络时序** —— 一问一答的往返延迟与连接生命周期；
//! 3. **进程崩溃恢复** —— 服务端被 `kill -9` 之后重启，盘上的权威 op 流还在不在。
//!
//! 一个进程边界会把上面三条全部变成"真的"。而没有这个二进制，"三人 1 小时压测"
//! （B1 / IT7）在物理上也无法进行：没人能起一个服务端让三个客户端连上去。
//!
//! # 用法
//!
//! ```text
//! draftlink-server --dir <数据目录> [--bind 127.0.0.1:0] [--max-rooms 64]
//!                  [--idle-steps 32] [--heartbeat-seconds 0] [--allow-non-loopback]
//! ```
//!
//! 启动后在 **stdout** 逐行打印自述信息（`data_dir=` / `eviction=` / `listening=`），
//! 每行都以 `\n` 结尾并**立刻 flush** —— 调用方（人、脚本、测试）靠 `listening=`
//! 那一行知道端口，所以它必须在开始服务**之前**就可见（不能等 stdout 缓冲被填满）。
//!
//! # 为什么默认只允许绑回环（G-52）
//!
//! 本版本的帧里只有客户端**自报**的 `room_id` 与 `actor`：没有身份凭证、没有房间权限
//! 检查。绑 `0.0.0.0` 等于把一个**无认证的写入端口**暴露给整个网络。因此默认拒绝
//! 非回环地址，而且这条检查发生在**打开数据目录与绑定端口之前**（有判据：
//! 被拒时连数据目录都不该被创建 —— "先拒绝"与"拒绝之后才发现已经动过手"是两回事）。
//! `--allow-non-loopback` 存在，但它必须被**显式写出来**，且会额外往 stderr 打一行
//! 风险提示：跨机器部署（B4 私有化交付）才该用它，用之前得先有权限模型或内网假设。

use std::io::Write as _;
use std::net::{SocketAddr, TcpListener, ToSocketAddrs as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use draftlink_model::Project;
use draftlink_server::registry::serve_directory;
use draftlink_server::{EvictionPolicy, RoomDirectory};
use draftlink_sync::{CredentialStore, Grant, RolePolicy};

/// 参数/用法错误（**没有**动过任何东西）。
const EXIT_USAGE: u8 = 2;
/// 拒绝绑定非回环地址（G-52 的使用纪律）。
const EXIT_REFUSED_NON_LOOPBACK: u8 = 3;
/// 打开目录/绑定端口/启动失败。
const EXIT_IO: u8 = 4;

/// 启动失败或用法错误的统一形状。
///
/// 不引入 `clap` / `anyhow`：这里只有六个参数，多一个依赖就多一份供应链面
/// （与 `apps/desktop` 刻意只开 `wry` 是同一个取舍）。错误必须带**退出码**，
/// 因为"被拒绝"（3）与"用法错"（2）对调用方是两件事。
#[derive(Debug, PartialEq, Eq)]
struct CliError {
    /// 给用户看的一句话。
    message: String,
    /// 进程退出码。
    code: u8,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_USAGE,
        }
    }

    fn io(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_IO,
        }
    }
}

/// 解析后的启动配置（**全部来自命令行**，没有藏在默认值里的部署决策）。
#[derive(Debug, Clone)]
struct Config {
    dir: PathBuf,
    bind: String,
    max_rooms: usize,
    /// `None` = 关掉空闲回收（房间全部常驻）。
    idle_steps: Option<u64>,
    heartbeat_seconds: u64,
    allow_non_loopback: bool,
    /// **权威侧的角色台账**（谁能在本服务端的房间里做什么）。
    ///
    /// 它是**启动配置**而不是运行期状态：见 [`draftlink_sync::RolePolicy`] ——
    /// 运行期可改的授权会在重启后悄悄回到配置值（"降级自己失效"）。
    roles: RolePolicy,
    /// **权威侧的凭证台账**（CHG-2026-007）：谁能以哪个 actor 的身份入室。
    ///
    /// 与角色台账同一条纪律：它来自**启动配置**，刻意没有运行期接口 ——
    /// 运行期能改的凭证会在重启后悄悄回到配置值（"我明明吊销了"）。
    credentials: CredentialStore,
}

/// 用法文本（`--help` 与用法错误共用一份，避免两处漂移）。
const USAGE: &str = "\
draftlink-server —— DraftLink 协同服务端（真实进程形态）

用法：
  draftlink-server --dir <数据目录> [选项]

选项：
  --dir <路径>              房间数据目录（必需；不存在则创建）
  --bind <地址>             监听地址，默认 127.0.0.1:0（0 = 让内核分配端口）
  --max-rooms <N>           同目录最多多少个房间，默认 64
  --idle-steps <N>          空闲多少个逻辑步之后放掉房间，默认 32；0 = 全部常驻
  --heartbeat-seconds <N>   每 N 秒打印一行存活自述，默认 0（不打）
  --role <actor=角色>       给某个 actor 授权（可重复）；角色见下
  --role-default <角色>     未登记 actor 的授权，默认 editor
  --actor-secret <actor=口令>  给某个 actor 配身份凭证（可重复；**同一个 actor 多把 = 轮换窗口**）
  --require-credentials     未配口令的 actor **也**拒绝入室（默认：只保护配了口令的那些人）
  --allow-non-loopback      允许绑非回环地址（**本版本无链路加密**，见 known-gaps G-52）
  --help                    打印本说明

角色（--role / --role-default 的取值）：
  host / editor / viewer / effects_artist     不带范围
  assistant:<轨道 id,轨道 id>[;<属性键,属性键>]  助理**必须**显式给范围

权限由**服务端配置**决定，不是客户端自报（客户端无法给自己提权）。
凭证（CHG-2026-007）：客户端出示的是**口令摘要**（线上不传口令本身），
服务端只保留摘要、从不打印；口令与摘要都不会出现在启动自述里。
**轮换（第 77 轮）**：同一个 actor 给**两把不同的口令**就进入轮换窗口（新旧同时有效）——
  ① 加上新口令（保留旧的）并重启 ⇒ 两边都能进；② 把新口令分发下去；
  ③ 删掉旧口令并重启 ⇒ 旧口令立刻失效。同一把口令写两次是**配置错误**（不是轮换）。
  自述里会显眼地写出「正在轮换的 actor」，因为**关窗口这件事要人去做**。
**它不加密链路**：明文链路上的摘要可以被重放（重放的那一份在轮换到之前一直好用）
⇒ 需要 TLS 或明确的内网假设，这是 G-52 的①，B4 交付前必须二选一。";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = match parse_args(&args) {
        Ok(Some(config)) => config,
        // `--help`：说明打到 stdout、退出码 0（它是被请求的输出，不是错误）。
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            // 用法错误打 stderr 并把说明附上：调用方多半是脚本或人，两样都需要。
            eprintln!("draftlink-server: {}", err.message);
            eprintln!("{USAGE}");
            return ExitCode::from(err.code);
        }
    };

    match run(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("draftlink-server: {}", err.message);
            ExitCode::from(err.code)
        }
    }
}

/// 取 `index + 1` 处的取值；缺了就报**用法错**（而不是用默认值兜底）。
///
/// 单独一个函数而不是闭包：闭包要可变借走 `index`，而循环体里同时还要推进它 ——
/// 那种写法在借用检查器眼里是"同一时刻两处可变借用"，读起来也更容易写错。
fn value_at(args: &[String], index: usize, name: &str) -> Result<String, CliError> {
    args.get(index + 1)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("{name} 后面缺少取值（用法见下）")))
}

/// 手写参数解析。
///
/// # 为什么不用 `clap`
///
/// 六个参数、一种形态（`--key value`），手写 40 行就能覆盖，而 `clap` 会把
/// 依赖面、构建时间与"版本升级带来的行为漂移"一并引入运行路径上的第一个进程。
/// 代价是"未知参数必须自己报错" —— 这一点由下面的 `other =>` 分支保证：
/// **不认识就报错，不静默忽略**（静默忽略会让"我明明写了 `--dir` 却用了别的目录"
/// 这种事故以"听起来合理"的方式发生）。
fn parse_args(args: &[String]) -> Result<Option<Config>, CliError> {
    let mut dir: Option<PathBuf> = None;
    let mut bind = "127.0.0.1:0".to_string();
    let mut max_rooms = 64usize;
    let mut idle_steps = Some(32u64);
    let mut heartbeat_seconds = 0u64;
    let mut allow_non_loopback = false;
    // 默认 = 所有人剪辑师（与既有行为一致；见 `RolePolicy`）。
    let mut roles = RolePolicy::default();
    // 默认 = 空凭证台账 + 不按名单之外要求凭证（与既有行为一致）。
    let mut credentials = CredentialStore::open();

    let mut index = 0usize;
    while index < args.len() {
        // 用 `get` 而不是下标：越界在这里是"不可能"的（循环条件保证），
        // 但仓库全局把 `indexing_slicing` 当错误，而这条规则值得守 ——
        // 它挡住的正是"我以为不可能越界"这类事故。
        let flag = args.get(index).cloned().unwrap_or_default();
        match flag.as_str() {
            "--help" | "-h" => return Ok(None),
            "--dir" => {
                dir = Some(PathBuf::from(value_at(args, index, "--dir")?));
                index += 2;
            }
            "--bind" => {
                bind = value_at(args, index, "--bind")?;
                index += 2;
            }
            "--max-rooms" => {
                let raw = value_at(args, index, "--max-rooms")?;
                max_rooms = raw.parse::<usize>().map_err(|e| {
                    CliError::usage(format!("--max-rooms 必须是整数（收到 {raw}）：{e}"))
                })?;
                if max_rooms == 0 {
                    return Err(CliError::usage(
                        "--max-rooms 不能为 0（那样一个房间也建不了）",
                    ));
                }
                index += 2;
            }
            "--idle-steps" => {
                let raw = value_at(args, index, "--idle-steps")?;
                let steps = raw.parse::<u64>().map_err(|e| {
                    CliError::usage(format!("--idle-steps 必须是非负整数（收到 {raw}）：{e}"))
                })?;
                // 0 是一个**有意义的取值**：关掉回收。不能用默认值兜底，否则
                // "我想让房间常驻"会被静默翻译成"32 步后回收"。
                idle_steps = if steps == 0 { None } else { Some(steps) };
                index += 2;
            }
            "--heartbeat-seconds" => {
                let raw = value_at(args, index, "--heartbeat-seconds")?;
                heartbeat_seconds = raw.parse::<u64>().map_err(|e| {
                    CliError::usage(format!("--heartbeat-seconds 必须是整数（收到 {raw}）：{e}"))
                })?;
                index += 2;
            }
            "--role" => {
                let spec = value_at(args, index, "--role")?;
                let (actor, grant) = parse_role_assignment(&spec)?;
                roles = roles.assign(actor, grant);
                index += 2;
            }
            "--role-default" => {
                let spec = value_at(args, index, "--role-default")?;
                let grant = Grant::parse_spec(&spec).map_err(|e| {
                    CliError::usage(format!("--role-default 的取值有问题（{spec}）：{e}"))
                })?;
                roles = roles.with_default(grant);
                index += 2;
            }
            "--actor-secret" => {
                let spec = value_at(args, index, "--actor-secret")?;
                let (actor, secret) = parse_actor_secret(&spec)?;
                credentials.assign(&actor, &secret).map_err(|e| {
                    CliError::usage(format!("--actor-secret 的取值有问题（{spec}）：{e}"))
                })?;
                index += 2;
            }
            "--require-credentials" => {
                credentials = credentials.require_all();
                index += 1;
            }
            "--allow-non-loopback" => {
                allow_non_loopback = true;
                index += 1;
            }
            other => {
                return Err(CliError::usage(format!("不认识的参数 `{other}`")));
            }
        }
    }

    let Some(dir) = dir else {
        return Err(CliError::usage(
            "--dir 是必需参数（服务端没有默认数据目录）",
        ));
    };
    Ok(Some(Config {
        dir,
        bind,
        max_rooms,
        idle_steps,
        heartbeat_seconds,
        allow_non_loopback,
        roles,
        credentials,
    }))
}

/// 解析 `--actor-secret` 的取值：`actor=口令`。
///
/// # 为什么口令原样交给 `CredentialStore`，而不是在这里先算摘要
///
/// 摘要公式只应有一处（[`draftlink_sync::credential_digest`]）：在这里再算一遍
/// 就是第二份真相，而两份摘要在某天漂移的表现是"所有人都进不去"。
/// 台账内部只保留摘要，`Config` 里也不留口令副本（它进不了启动自述）。
///
/// # 空 actor / 空口令必须报错
///
/// 空 actor 的条目永远匹配不到任何参与者（配置静默失效）；空口令等于没有凭证
/// （想表达"不要求"就该**不配置**，而不是配一个空串）—— 两条都由
/// `CredentialStore::assign` 给出可读理由，这里只负责把它变成**用法错误**。
fn parse_actor_secret(spec: &str) -> Result<(String, String), CliError> {
    let Some((actor, secret)) = spec.split_once('=') else {
        return Err(CliError::usage(format!(
            "--actor-secret 的格式是 `actor=口令`（收到 `{spec}`）——\
             注意口令可能含 `=`，只有**第一个** `=` 是分隔符"
        )));
    };
    Ok((actor.trim().to_string(), secret.to_string()))
}

/// 解析 `--role` 的取值：`actor=角色`。
///
/// # 为什么空 actor 必须报错（而不是"当成没配"）
///
/// 台账是按 actor 查的；一个空 actor 的条目**永远匹配不到任何参与者**，
/// 于是"我明明配了权限"会表现为"配置没有生效"。配置错误必须在启动那一刻响亮地失败 ——
/// 静默忽略一条写错的权限，正是"看起来在工作的保护"（B-75 那一族）。
fn parse_role_assignment(spec: &str) -> Result<(String, Grant), CliError> {
    let Some((actor, role)) = spec.split_once('=') else {
        return Err(CliError::usage(format!(
            "--role 的格式是 `actor=角色`（收到 `{spec}`，例如 `--role alice=viewer`）"
        )));
    };
    let actor = actor.trim();
    if actor.is_empty() {
        return Err(CliError::usage(format!(
            "--role 的 actor 不能为空（收到 `{spec}`）—— 空 actor 永远匹配不到任何参与者，\
             那条配置会静默失效"
        )));
    }
    let grant = Grant::parse_spec(role)
        .map_err(|e| CliError::usage(format!("--role {} 的取值有问题（{spec}）：{e}", actor)))?;
    Ok((actor.to_string(), grant))
}

/// 解析监听地址，并在**动任何东西之前**执行回环纪律检查。
///
/// 返回具体地址（不是字符串）：`--bind localhost:0` 这类主机名会被解析成 IP，
/// 而"到底绑到了哪里"必须由**解析后的地址**判断 —— 用字符串前缀判断会被
/// `127.0.0.1.evil.com` 之类绕过，那种判断方式本身就是一处缺陷。
fn resolve_bind(config: &Config) -> Result<SocketAddr, CliError> {
    let mut resolved = config
        .bind
        .to_socket_addrs()
        .map_err(|e| CliError::usage(format!("--bind 解析失败（{}）：{e}", config.bind)))?;
    let addr = resolved
        .next()
        .ok_or_else(|| CliError::usage(format!("--bind 没有解析出地址：{}", config.bind)))?;

    if !addr.ip().is_loopback() && !config.allow_non_loopback {
        return Err(CliError {
            code: EXIT_REFUSED_NON_LOOPBACK,
            message: format!(
                "拒绝绑定非回环地址 {addr}：本版本的帧里只有客户端自报的 room_id / actor，\
                 没有身份凭证与房间权限检查（known-gaps G-52）—— 绑上去等于把一个\
                 无认证的写入端口暴露给整个网络。跨机器部署请显式加 --allow-non-loopback，\
                 并先确认已有权限模型或明确的内网假设"
            ),
        });
    }
    Ok(addr)
}

/// 打开目录 → 绑定端口 → 打印自述 → 常驻服务。
fn run(config: &Config) -> Result<(), CliError> {
    // ① 回环检查必须发生在创建目录/绑定端口**之前**：被拒的启动不该留下任何痕迹。
    let addr = resolve_bind(config)?;
    if !addr.ip().is_loopback() {
        // 显式写出来才对：这一行是"有人主动选择了暴露"的唯一可见证据。
        eprintln!(
            "draftlink-server: 警告 —— 正在绑定非回环地址 {addr}，\
             本版本无认证授权（G-52），任何能连上的人都可冒充任意 actor 推 op、读取任意房间"
        );
    }

    // ② 数据目录（不存在则创建）。
    let eviction = match config.idle_steps {
        Some(steps) => EvictionPolicy {
            idle_steps: steps,
            enabled: true,
        },
        None => EvictionPolicy::never(),
    };
    let directory = RoomDirectory::open(
        &config.dir,
        Project::empty("proj-server", "协同服务端"),
        config.max_rooms,
        eviction,
    )
    .map_err(|e| CliError::io(format!("打开数据目录 {} 失败：{e}", config.dir.display())))?
    // 权限台账是**部署配置**：每个房间（含按需新建的）都继承它。
    .with_role_policy(config.roles.clone())
    // 凭证台账同理是**部署配置**：每个房间（含按需新建的）都继承它。
    .with_credentials(config.credentials.clone());

    // ③ 绑定端口（地址由调用方显式给出，绝不藏在默认值里 —— G-52 的同一条纪律）。
    let listener =
        TcpListener::bind(addr).map_err(|e| CliError::io(format!("绑定 {addr} 失败：{e}")))?;
    let bound = listener
        .local_addr()
        .map_err(|e| CliError::io(format!("拿不到监听地址：{e}")))?;

    // ④ 自述（必须在开始服务之前可见，且必须立刻 flush）。
    self_report(config, bound, &directory)?;

    let directory = Arc::new(directory);
    let heartbeat_directory = Arc::clone(&directory);
    // `serve_directory` 自己起线程接收连接，返回后主线程只需常驻。
    serve_directory(listener, directory).map_err(|e| CliError::io(format!("启动服务失败：{e}")))?;

    heartbeat_loop(config.heartbeat_seconds, &heartbeat_directory);
    Ok(())
}

/// 打印启动自述，并**立刻 flush**。
///
/// 测试与脚本靠 `listening=` 这一行拿端口：如果它躺在 stdout 缓冲里等进程退出，
/// 调用方就只能靠 sleep 猜 —— 那正是"不可判定的启动"。
fn self_report(
    config: &Config,
    bound: SocketAddr,
    directory: &RoomDirectory,
) -> Result<(), CliError> {
    let eviction = match config.idle_steps {
        Some(steps) => format!("enabled(idle_steps={steps})"),
        None => "disabled".to_string(),
    };
    let lines = [
        format!(
            "draftlink-server {}（协议 {}）",
            env!("CARGO_PKG_VERSION"),
            draftlink_sync::PROTOCOL_VERSION.trim()
        ),
        format!("data_dir={}", config.dir.display()),
        format!("eviction={eviction}"),
        format!("max_rooms={}", config.max_rooms),
        // 权限台账必须**在启动自述里看得见**：配置错了（例如把某个 actor 写成了
        // 不存在的角色）不该靠"用户投诉改不动"才发现。
        format!("roles={}", directory.role_policy().describe()),
        // 凭证台账同样要**在启动自述里看得见**，但它只说"配了谁" ——
        // 口令与摘要一个字都不许进日志（CredentialStore::describe 保证这一点）。
        format!("credentials={}", directory.credentials().describe()),
        format!("known_rooms={}", directory.known_count()),
        format!("listening={bound}"),
    ];
    let mut stdout = std::io::stdout();
    for line in &lines {
        writeln!(stdout, "{line}").map_err(|e| CliError::io(format!("写 stdout 失败：{e}")))?;
    }
    stdout
        .flush()
        .map_err(|e| CliError::io(format!("flush stdout 失败：{e}")))?;
    Ok(())
}

/// 存活自述：每 `seconds` 秒打印一行房间计数（`0` = 不打）。
///
/// 为什么值得有：服务端的失效形态是"**什么都没发生**"（进程还在、端口还开着、
/// 但没人再服务）—— 那种形态在进程管理器里看起来完全健康。一行周期性的自述
/// 让"它还活着且还在报数"变成可观测事实，也让"日志停在某一行"成为可判断的信号。
fn heartbeat_loop(seconds: u64, directory: &RoomDirectory) {
    if seconds == 0 {
        // 关闭时也要**常驻**，不能返回 —— 返回等于进程退出、服务停掉。
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3_600));
        }
    }
    loop {
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        println!(
            "heartbeat step={} known_rooms={} loaded_rooms={} evicted={}",
            directory.step(),
            directory.known_count(),
            directory.loaded_count(),
            directory.evicted_count()
        );
        // 心跳的价值全在"及时可见"上，因此同样立即 flush。
        let _ = std::io::stdout().flush();
    }
}

#[cfg(test)]
mod tests {
    //! 参数解析与回环纪律的 L1 判据。
    //!
    //! 这两件事**必须**在单元层判：它们是"用法错误"与"拒绝暴露"的唯一防线，
    //! 而进程级测试只能覆盖其中几条路径（起进程贵、组合多）。
    //! 与 `server_process.rs` 的分工：这里判**决定**，那里判**真的落到了进程边界上**。

    use super::{parse_args, resolve_bind, Config, EXIT_REFUSED_NON_LOOPBACK, EXIT_USAGE};
    use std::path::PathBuf;

    fn args(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|s| (*s).to_string()).collect()
    }

    fn config(raw: &[&str]) -> Config {
        match parse_args(&args(raw)) {
            Ok(Some(config)) => config,
            other => unreachable!("这组参数应当解析成配置：{other:?}"),
        }
    }

    #[test]
    fn defaults_are_loopback_and_eviction_on() {
        let parsed = config(&["--dir", "data"]);
        assert_eq!(parsed.dir, PathBuf::from("data"));
        assert_eq!(parsed.bind, "127.0.0.1:0", "默认必须是回环（G-52）");
        assert_eq!(parsed.max_rooms, 64);
        assert_eq!(parsed.idle_steps, Some(32), "默认回收是开着的");
        assert!(!parsed.allow_non_loopback);
        assert_eq!(
            resolve_bind(&parsed).map(|a| a.ip().is_loopback()),
            Ok(true),
            "默认配置必须解析到回环地址"
        );
    }

    #[test]
    fn idle_steps_zero_means_resident_not_defaulted() {
        // 0 是**有意义的取值**（关掉回收），不能被默认值悄悄顶掉。
        assert_eq!(
            config(&["--dir", "d", "--idle-steps", "0"]).idle_steps,
            None
        );
        assert_eq!(
            config(&["--dir", "d", "--idle-steps", "5"]).idle_steps,
            Some(5)
        );
    }

    #[test]
    fn a_missing_dir_is_a_usage_error() {
        let err = match parse_args(&args(&["--max-rooms", "4"])) {
            Err(err) => err,
            Ok(other) => unreachable!("缺少 --dir 必须报错，而不是{other:?}"),
        };
        assert_eq!(err.code, EXIT_USAGE);
        assert!(err.message.contains("--dir"), "错误必须点名缺的参数");
    }

    #[test]
    fn the_role_flags_land_in_the_policy_and_defaults_stay_editor() {
        // 不配 = 所有人剪辑师（与既有行为一致）；配了就看得到。
        let bare = config(&["--dir", "d"]);
        assert_eq!(bare.roles.exception_count(), 0);
        assert!(bare.roles.describe().contains("默认 剪辑师"));

        let configured = config(&[
            "--dir",
            "d",
            "--role",
            "alice=viewer",
            "--role",
            "bob=assistant:track-audio-1;volume",
            "--role-default",
            "viewer",
        ]);
        assert_eq!(
            configured.roles.grant_of("alice").role(),
            draftlink_sync::GovernanceRole::Viewer
        );
        assert_eq!(
            configured.roles.grant_of("bob").role(),
            draftlink_sync::GovernanceRole::Assistant
        );
        assert!(configured
            .roles
            .grant_of("bob")
            .scope()
            .allows_track("track-audio-1"));
        // 名单外的人拿到被收紧的默认值 —— "只允许名单里的人编辑"这种做法要能表达。
        assert_eq!(
            configured.roles.grant_of("carol").role(),
            draftlink_sync::GovernanceRole::Viewer
        );
    }

    #[test]
    fn the_credential_flags_land_in_the_store_and_never_leak_the_secret() {
        // 不配 = 空台账 + 不强制（与既有行为一致）。
        let bare = config(&["--dir", "d"]);
        assert!(!bare.credentials.requires_all());
        assert!(!bare.credentials.is_configured("alice"));
        assert!(bare.credentials.describe().contains("谁都没配口令"));

        let configured = config(&[
            "--dir",
            "d",
            "--actor-secret",
            "alice=s3cret",
            "--actor-secret",
            "bob=b0b",
            "--require-credentials",
        ]);
        assert!(configured.credentials.is_configured("alice"));
        assert!(configured.credentials.requires_all());
        // **启动自述里只出现"配了谁"**：口令与摘要一个字都不许有
        // （这段文本会进日志、进 CI 输出、进工单）。
        let described = configured.credentials.describe();
        assert!(described.contains("alice") && described.contains("一律要求凭证"));
        assert!(
            !described.contains("s3cret") && !described.contains("b0b"),
            "自述里不许有口令：{described}"
        );
        // 口令里可以含 `=`（只有第一个 `=` 是分隔符）。
        let weird = config(&["--dir", "d", "--actor-secret", "carol=a=b=c"]);
        assert!(weird.credentials.is_configured("carol"));
        assert!(weird.credentials.check("carol", "").is_err());
        assert!(weird
            .credentials
            .check(
                "carol",
                &draftlink_sync::credential_digest("carol", "a=b=c")
            )
            .is_ok());
    }

    #[test]
    fn two_secrets_for_one_actor_open_a_rotation_window() {
        // 轮换的**第一步**就是"同一个 actor 在命令行上出现两次、口令不同"。
        let rotating = config(&[
            "--dir",
            "d",
            "--actor-secret",
            "alice=rot-new-9f1",
            "--actor-secret",
            "alice=rot-old-2c7",
        ]);
        assert_eq!(rotating.credentials.valid_secret_count("alice"), 2);
        assert!(
            rotating
                .credentials
                .check(
                    "alice",
                    &draftlink_sync::credential_digest("alice", "rot-old-2c7")
                )
                .is_ok()
                && rotating
                    .credentials
                    .check(
                        "alice",
                        &draftlink_sync::credential_digest("alice", "rot-new-9f1")
                    )
                    .is_ok(),
            "窗口开着时**两把都要能进**（否则这不是轮换，是一次硬切换）"
        );
        let described = rotating.credentials.describe();
        assert!(
            described.contains("正在轮换的 actor") && described.contains("alice（2 把）"),
            "启动自述必须点出「正在轮换」（关窗口要人去做，藏起来就等于没做）：{described}"
        );
        // 秘密一个字都不许进自述（夹具用**不可能出现在提示语里**的取值，免得断言被措辞碰瓷）。
        assert!(
            !described.contains("rot-old-2c7") && !described.contains("rot-new-9f1"),
            "自述里不许有口令：{described}"
        );
    }

    #[test]
    fn malformed_credential_flags_are_usage_errors() {
        for raw in [
            vec!["--dir", "d", "--actor-secret", "alice"],
            vec!["--dir", "d", "--actor-secret", "=s3cret"],
            vec!["--dir", "d", "--actor-secret", "alice="],
            vec![
                "--dir",
                "d",
                "--actor-secret",
                "alice=s",
                "--actor-secret",
                "alice=s",
            ],
        ] {
            let err = match parse_args(&args(&raw)) {
                Err(err) => err,
                Ok(other) => unreachable!("{raw:?} 必须是用法错误，而不是{other:?}"),
            };
            assert_eq!(err.code, EXIT_USAGE, "{raw:?}");
            assert!(
                err.message.contains("--actor-secret"),
                "{raw:?} 的错误必须点名那个参数：{}",
                err.message
            );
        }
    }

    #[test]
    fn malformed_role_flags_are_usage_errors() {
        // 每一条都必须**响亮报错**：写错的权限会以"我明明配了"的方式静默失效。
        for raw in [
            vec!["--dir", "d", "--role", "alice"],
            vec!["--dir", "d", "--role", "=viewer"],
            vec!["--dir", "d", "--role", "alice=boss"],
            vec!["--dir", "d", "--role", "alice=assistant"],
            vec!["--dir", "d", "--role-default", "nonsense"],
            vec!["--dir", "d", "--role-default", "assistant"],
        ] {
            let err = match parse_args(&args(&raw)) {
                Err(err) => err,
                Ok(other) => unreachable!("{raw:?} 必须是用法错误，而不是{other:?}"),
            };
            assert_eq!(err.code, EXIT_USAGE, "{raw:?}");
            assert!(
                err.message.contains("--role"),
                "{raw:?} 的错误必须点名那个参数：{}",
                err.message
            );
        }
    }

    #[test]
    fn unknown_flags_are_refused_not_ignored() {
        // 静默忽略未知参数会让"我明明写了 --dir 却用了别的目录"这类事故
        // 以听起来合理的方式发生。
        let err = match parse_args(&args(&["--dir", "d", "--dir2", "x"])) {
            Err(err) => err,
            Ok(other) => unreachable!("未知参数必须报错，而不是{other:?}"),
        };
        assert!(err.message.contains("--dir2"), "错误必须点名那个参数");
    }

    #[test]
    fn a_flag_without_its_value_is_refused() {
        let err = match parse_args(&args(&["--dir"])) {
            Err(err) => err,
            Ok(other) => unreachable!("缺取值必须报错，而不是{other:?}"),
        };
        assert!(err.message.contains("--dir"));
    }

    #[test]
    fn help_is_not_an_error() {
        assert!(
            matches!(parse_args(&args(&["--help"])), Ok(None)),
            "--help 是被请求的输出，不是错误"
        );
    }

    #[test]
    fn non_loopback_is_refused_unless_asked_for_explicitly() {
        let refused = config(&["--dir", "d", "--bind", "0.0.0.0:8080"]);
        let err = match resolve_bind(&refused) {
            Err(err) => err,
            Ok(addr) => unreachable!("绑 0.0.0.0 必须被拒绝，却解析成了 {addr}"),
        };
        assert_eq!(err.code, EXIT_REFUSED_NON_LOOPBACK);
        assert!(
            err.message.contains("G-52"),
            "拒绝的理由必须指向权限模型缺口，而不是一句『不允许』"
        );

        // 显式写了才放行 —— 而且用的是**解析后的地址**判定。
        let allowed = config(&[
            "--dir",
            "d",
            "--bind",
            "0.0.0.0:8080",
            "--allow-non-loopback",
        ]);
        assert_eq!(
            resolve_bind(&allowed).map(|a| a.ip().is_loopback()),
            Ok(false)
        );
    }

    #[test]
    fn ipv6_loopback_is_allowed_and_ipv6_any_is_not() {
        // 回环纪律不能只在 IPv4 上成立：[::1] 是回环，[::] 是"所有接口"。
        let v6_loopback = config(&["--dir", "d", "--bind", "[::1]:0"]);
        assert_eq!(
            resolve_bind(&v6_loopback).map(|a| a.ip().is_loopback()),
            Ok(true)
        );
        let v6_any = config(&["--dir", "d", "--bind", "[::]:8080"]);
        assert!(resolve_bind(&v6_any).is_err(), "[::] 必须被拒绝");
    }

    #[test]
    fn a_hostname_is_resolved_before_the_loopback_check() {
        // 用字符串前缀判断回环会被主机名绕过；这里要求按**解析后的地址**判定。
        let localhost = config(&["--dir", "d", "--bind", "localhost:0"]);
        assert_eq!(
            resolve_bind(&localhost).map(|a| a.ip().is_loopback()),
            Ok(true),
            "localhost 解析后是回环，应当放行"
        );
    }
}
