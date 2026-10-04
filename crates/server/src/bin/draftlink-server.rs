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
/// 交付前自检发现了**必须改**的问题（`--self-check`；与"启动失败"分开，
/// 因为自检根本没试过启动，而调用方要能区分"配置不可交付"与"启动挂了"）。
const EXIT_SELF_CHECK_FAILED: u8 = 5;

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
    /// `true` = 只做**交付前自检**然后退出（不起服务）。
    ///
    /// 为什么它必须是一个**独立的模式**而不是"启动时顺便打几行"：交付前的自检要在
    /// **不占端口、不建数据目录、不写任何状态**的前提下把这份配置的问题说清楚 ——
    /// 交付现场常常是在客户机上、在"还没决定什么时候真正开服"的时候跑它。
    self_check: bool,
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
  --self-check              只做**交付前自检**：打印这份配置有什么问题，然后退出（不起服务）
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

    // `--self-check`：只做交付前自检，**不占端口、不起服务**（交付现场常要在
    // "还没决定什么时候真正开服"的时候跑它）。
    if config.self_check {
        return match run_self_check(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("draftlink-server: {}", err.message);
                ExitCode::from(err.code)
            }
        };
    }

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
    let mut self_check = false;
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
            "--self-check" => {
                self_check = true;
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
        self_check,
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

/// 自检结论的严重度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Severity {
    /// **必须改**：这份配置按下去就是个错的（自检退出码非 0）。
    Error,
    /// **要人确认**：不是必然错，但有一个具体的后果要人点头。
    Warning,
}

/// 一条自检结论：说清"是什么"与"该怎么办"。
///
/// 两者分开是刻意的：本仓的硬规矩是"拒绝必须可操作"（§1.2），而自检的价值全在
/// 第二列 —— 只说"有问题"的报告会让人关掉它。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    severity: Severity,
    /// 事实（配置里到底写了什么）。
    what: String,
    /// **该怎么做**（一条可执行的建议）。
    action: String,
}

impl Finding {
    fn error(what: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            what: what.into(),
            action: action.into(),
        }
    }

    fn warning(what: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            what: what.into(),
            action: action.into(),
        }
    }
}

/// **交付前自检**（`--self-check`）：把这份配置的问题一次说清（纯函数，好判）。
///
/// # 它为什么值得存在（私有化交付的现场）
///
/// 部署期最容易出的事不是"服务端起不来"，而是**它起来了、而且看起来一切正常**：
/// 角色配了但凭证没配（任何人自称那个名字就继承他的角色）、轮换窗口忘了关、
/// 绑了非回环却没有任何凭证……这些形态在启动自述里**都是合法文本**，
/// 要靠人把两行自述对着看才发现。自检把它们变成"一条有着落的结论"。
///
/// # 判据边界
///
/// 这里**不碰盘**（数据目录可写性由 [`data_dir_finding`] 单独判，因为它要动文件系统）；
/// 也不起服务、不占端口 —— 交付现场可以在决定开服之前先跑它。
fn deployment_findings(config: &Config) -> Vec<Finding> {
    let mut findings = Vec::new();

    // ⓪ 地址本身能不能通过回环纪律 —— **调 `resolve_bind` 那一个实现**，不在这里重写一遍
    //    规则（两份规则必然漂移，而漂移的表现是"自检说没问题、启动却被拒"）。
    if let Err(error) = resolve_bind(config) {
        findings.push(Finding::error(
            format!("监听地址过不了回环纪律：{}", error.message),
            "改成回环地址（127.0.0.1:0），或显式接受风险加上 --allow-non-loopback",
        ));
    }

    // ① 绑非回环 + 没有任何凭证 = 谁能连上谁就能编辑（本版本链路还是明文）。
    if config.allow_non_loopback {
        if !config.credentials.requires_all() && config.credentials.configured_actors().is_empty() {
            findings.push(Finding::error(
                "允许绑非回环地址（--allow-non-loopback），而**一个凭证都没配**",
                "先给要进来的人配 --actor-secret（或加 --require-credentials 一律关门）；\
                 否则任何能连上这个端口的人都能改这份工程，而且链路是明文",
            ));
        } else {
            // 配了凭证也要说清"明文链路"这件事：摘要可被嗅探、可被重放（G-52 的①）。
            findings.push(Finding::warning(
                "允许绑非回环地址（--allow-non-loopback）：**本版本无链路加密**",
                "确认这是可信内网（或先上 TLS）；链路加密的取舍见 known-gaps G-52 的①，\
                 它是 B4 交付前必须做的决定",
            ));
        }
    }

    // ② 角色配了、凭证没配 —— 两份台账各说各话（**本仓最想要的那种"看起来在工作的保护"**）。
    let mut unauthenticated: Vec<&str> = Vec::new();
    let mut locked_out: Vec<&str> = Vec::new();
    for actor in config.roles.exception_actors() {
        if config.credentials.is_configured(actor) {
            continue;
        }
        if config.credentials.requires_all() {
            locked_out.push(actor);
        } else {
            unauthenticated.push(actor);
        }
    }
    if !unauthenticated.is_empty() {
        findings.push(Finding::warning(
            format!(
                "这些 actor 配了角色、却**没有配凭证**：{} —— 任何人都可以自称他们，\
                 直接继承他们的角色（提权可被冒充）",
                unauthenticated.join("、")
            ),
            "给这些人各配一条 --actor-secret；或者加 --require-credentials 一律关门\
             （那样他们必须出示口令才能进，代价是没配口令的人谁也进不来）",
        ));
    }
    if !locked_out.is_empty() {
        findings.push(Finding::warning(
            format!(
                "这些 actor 配了角色、却没有配凭证，而 `--require-credentials` 开着 ⇒ \
                 他们**根本进不来**：{}",
                locked_out.join("、")
            ),
            "补上 --actor-secret，或者把 --require-credentials 关掉（那会让没配口令的人也能进）",
        ));
    }

    // ③ 轮换窗口还开着（第 77 轮）：旧口令**一直**有效，而关窗口要人去做。
    let rotating = config.credentials.rotating_actors();
    if !rotating.is_empty() {
        findings.push(Finding::warning(
            format!(
                "凭证轮换窗口还开着（新旧口令同时有效）：{}",
                rotating
                    .iter()
                    .map(|(actor, count)| format!("{actor}（{count} 把）"))
                    .collect::<Vec<_>>()
                    .join("、")
            ),
            "新口令分发完之后，删掉旧口令并重启 —— 否则旧口令一直有效\
             （离职的人、泄漏过的那一份都能一直进来）",
        ));
    }

    findings
}

/// 数据目录可写性（**唯一**要动盘的一项检查）。
///
/// 它必须真的写一个探针文件再删掉：只判 `is_dir()` 会漏掉"目录在、但只读/被策略挡住"
/// 这一类（本仓在沙箱里就撞过 `os error 5`）。探针文件名固定且短，失败时会把
/// 系统给的原话带上（"写不进去"四个字对排查没有价值）。
fn data_dir_finding(dir: &std::path::Path) -> Option<Finding> {
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Some(Finding::error(
            format!("数据目录建不出来：{}（{error}）", dir.display()),
            "换一个本进程能写的目录（交付现场常见原因是权限或只读盘），或者先把目录建好",
        ));
    }
    let probe = dir.join(".draftlink-self-check-probe");
    match std::fs::write(&probe, b"draftlink self check") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            None
        }
        Err(error) => Some(Finding::error(
            format!("数据目录写不进去：{}（{error}）", dir.display()),
            "这个目录必须可写（房间的 ops.ndjson 与 room.json 都写在这里）；\
             换目录或改权限后再跑一次自检",
        )),
    }
}

/// 自检报告的全文（**屏幕与日志同一份文本**：B-81 的教训）。
fn render_self_check(config: &Config, findings: &[Finding]) -> String {
    let errors = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    let warnings = findings.len().saturating_sub(errors);
    let verdict = if errors == 0 {
        format!("自检结论：通过（{warnings} 条要人确认）")
    } else {
        format!("自检结论：**不可交付**（{errors} 个错误、{warnings} 条要人确认）")
    };
    let mut text = String::new();
    text.push_str("DraftLink 服务端 · 交付前自检\n");
    text.push_str(&format!("{verdict}\n"));
    text.push_str("\n-- 这份配置是什么 --\n");
    text.push_str(&format!("数据目录：{}\n", config.dir.display()));
    text.push_str(&format!("监听地址：{}\n", config.bind));
    text.push_str(&format!(
        "空闲回收：{}\n",
        match config.idle_steps {
            Some(steps) => format!("{steps} 个逻辑步之后放掉房间"),
            None => "关（房间全部常驻）".to_string(),
        }
    ));
    text.push_str(&format!("房间上限：{}\n", config.max_rooms));
    text.push_str(&format!("角色台账：{}\n", config.roles.describe()));
    text.push_str(&format!("凭证台账：{}\n", config.credentials.describe()));
    text.push_str("\n-- 该做什么 --\n");
    if findings.is_empty() {
        text.push_str("没有发现问题：这份配置可以交付。\n");
    } else {
        for (index, finding) in findings.iter().enumerate() {
            let label = match finding.severity {
                Severity::Error => "错误",
                Severity::Warning => "要人确认",
            };
            text.push_str(&format!(
                "{}. 【{label}】{}\n   → {}\n",
                index.saturating_add(1),
                finding.what,
                finding.action
            ));
        }
    }
    text
}

/// 自检模式：打印报告，**不起服务**；有错误就返回可区分的退出码。
fn run_self_check(config: &Config) -> Result<(), CliError> {
    let mut findings = deployment_findings(config);
    if let Some(finding) = data_dir_finding(&config.dir) {
        findings.push(finding);
    }
    let text = render_self_check(config, &findings);
    print!("{text}");
    let _ = std::io::stdout().flush();
    let errors = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    if errors > 0 {
        return Err(CliError {
            message: format!("自检发现 {errors} 个必须改的问题（详见上面的报告）"),
            code: EXIT_SELF_CHECK_FAILED,
        });
    }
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

    use super::{
        data_dir_finding, deployment_findings, parse_args, render_self_check, resolve_bind,
        run_self_check, Config, Severity, EXIT_IO, EXIT_REFUSED_NON_LOOPBACK,
        EXIT_SELF_CHECK_FAILED, EXIT_USAGE,
    };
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

    // --- 交付前自检（`--self-check`；第 78 轮）---------------------------------

    /// **默认配置不许被自检挑毛病**（没有假阳性，否则现场的人会学会忽略它）。
    #[test]
    fn the_default_configuration_passes_the_self_check() {
        let bare = config(&["--dir", "d"]);
        assert!(
            deployment_findings(&bare).is_empty(),
            "默认配置（回环、无角色、无凭证）不许有任何结论：{:?}",
            deployment_findings(&bare)
        );
        let report = render_self_check(&bare, &deployment_findings(&bare));
        assert!(report.contains("自检结论：通过"), "{report}");
        assert!(report.contains("没有发现问题"), "{report}");
    }

    /// **配了角色却没配凭证**：两份台账各说各话 ⇒ 任何人自称他就继承他的角色。
    ///
    /// 这是本轮最值钱的一条：这种配置在启动自述里**两行都是合法文本**，
    /// 靠人眼对着看根本发现不了。
    #[test]
    fn a_role_without_a_credential_is_called_out_as_impersonatable() {
        let exposed = config(&["--dir", "d", "--role", "alice=host"]);
        let findings = deployment_findings(&exposed);
        let text = render_self_check(&exposed, &findings);
        assert!(
            text.contains("alice") && text.contains("提权可被冒充"),
            "必须点名 actor 并说清后果：{text}"
        );
        assert!(
            text.contains("--actor-secret") && text.contains("--require-credentials"),
            "必须给出两条可执行的做法：{text}"
        );

        // 同一份配置打开 `--require-credentials`：不再是"可被冒充"，而是**他进不来**。
        let locked = config(&[
            "--dir",
            "d",
            "--role",
            "alice=host",
            "--require-credentials",
        ]);
        let text = render_self_check(&locked, &deployment_findings(&locked));
        assert!(
            text.contains("根本进不来"),
            "开了 `--require-credentials` 之后是另一个后果（配了角色的人进不来）：{text}"
        );
        assert!(!text.contains("提权可被冒充"), "{text}");

        // 补上凭证 ⇒ 这条结论消失（自检不是"永远报同一句话"）。
        let fixed = config(&[
            "--dir",
            "d",
            "--role",
            "alice=host",
            "--actor-secret",
            "alice=rot-a1",
        ]);
        let text = render_self_check(&fixed, &deployment_findings(&fixed));
        assert!(!text.contains("没有配凭证"), "{text}");
    }

    /// **绑非回环**：没有任何凭证是**错误**（谁能连上谁就能改），配了凭证是**警告**
    /// （链路仍是明文：摘要可被嗅探与重放，G-52 的①）。
    #[test]
    fn binding_a_non_loopback_address_is_an_error_without_credentials() {
        let naked = config(&["--dir", "d", "--bind", "0.0.0.0:0", "--allow-non-loopback"]);
        let findings = deployment_findings(&naked);
        assert_eq!(
            findings
                .iter()
                .filter(|finding| finding.severity == Severity::Error)
                .count(),
            1,
            "一个错误（无凭证暴露）：{findings:?}"
        );
        let text = render_self_check(&naked, &findings);
        assert!(text.contains("不可交付"), "{text}");
        assert!(text.contains("明文"), "{text}");

        // 配上凭证 + 关门 ⇒ 只剩"链路是明文"这条要人确认的警告。
        let protected = config(&[
            "--dir",
            "d",
            "--bind",
            "0.0.0.0:0",
            "--allow-non-loopback",
            "--actor-secret",
            "alice=rot-a1",
            "--require-credentials",
        ]);
        let findings = deployment_findings(&protected);
        assert_eq!(findings.len(), 1, "{findings:?}");
        let only = findings
            .first()
            .unwrap_or_else(|| unreachable!("上面刚断言过一条"));
        assert_eq!(only.severity, Severity::Warning);
        assert!(only.what.contains("无链路加密"), "{findings:?}");
    }

    /// **回环纪律不在自检里重写一遍**：地址本身过不了就报错，而且理由来自同一个实现。
    #[test]
    fn a_non_loopback_bind_without_the_flag_is_reported_by_the_self_check() {
        let unguarded = config(&["--dir", "d", "--bind", "0.0.0.0:0"]);
        let findings = deployment_findings(&unguarded);
        assert!(
            findings
                .iter()
                .any(|finding| finding.what.contains("回环纪律")),
            "自检必须预报「启动会被拒」这件事：{findings:?}"
        );
    }

    /// 轮换窗口还开着 ⇒ 自检要点出来（关窗口是人要做的事）。
    #[test]
    fn an_open_rotation_window_is_reported_by_the_self_check() {
        let rotating = config(&[
            "--dir",
            "d",
            "--actor-secret",
            "alice=rot-new-9f1",
            "--actor-secret",
            "alice=rot-old-2c7",
        ]);
        let text = render_self_check(&rotating, &deployment_findings(&rotating));
        assert!(text.contains("轮换窗口还开着"), "{text}");
        assert!(text.contains("删掉旧口令并重启"), "{text}");
    }

    /// 数据目录检查**真的动盘**（只判 `is_dir()` 会漏掉"目录在、但写不进去"），
    /// 而且**不许留下东西**。
    #[test]
    fn the_data_dir_check_writes_a_probe_and_cleans_up_after_itself() {
        let dir = std::env::temp_dir().join(format!("draftlink-self-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            data_dir_finding(&dir).is_none(),
            "新建目录这条路必须通过（而且它顺带把目录建出来了）"
        );
        assert!(
            std::fs::read_dir(&dir)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false),
            "自检**不许**在数据目录里留下探针文件"
        );

        // 拿一个**已存在的文件**当数据目录：建不出来 ⇒ 一条错误（可判定、不依赖权限技巧）。
        let file = dir.join("这是一个文件");
        std::fs::write(&file, b"x").unwrap_or_else(|e| unreachable!("{e}"));
        let finding = data_dir_finding(&file).unwrap_or_else(|| unreachable!("必须报错"));
        assert_eq!(finding.severity, Severity::Error);
        assert!(finding.what.contains("建不出来"), "{finding:?}");
        assert!(!finding.action.trim().is_empty(), "拒绝必须可操作");

        // **这一条是"探针必须真的写"的判据**：目录在、`is_dir()` 也真，但探针那个路径
        // 被一个**同名目录**占着 ⇒ 只有真的去写才会发现写不进去。
        // （拿掉探针只留 `create_dir_all` + `is_dir()` 的实现，会在这一条上红。）
        let blocked = std::env::temp_dir().join(format!(
            "draftlink-self-check-blocked-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&blocked);
        std::fs::create_dir_all(blocked.join(".draftlink-self-check-probe"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let finding = data_dir_finding(&blocked).unwrap_or_else(|| {
            unreachable!("探针路径写不进去必须被发现（只判 is_dir 是发现不了的）")
        });
        assert_eq!(finding.severity, Severity::Error);
        assert!(finding.what.contains("写不进去"), "{finding:?}");
        let _ = std::fs::remove_dir_all(&blocked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--self-check` 的退出码：有错误 ⇒ 可区分的一个码（与"用法错"和"启动失败"都不同）。
    #[test]
    fn the_self_check_exit_code_separates_bad_configuration_from_startup_failure() {
        let bad = config(&["--dir", "d", "--bind", "0.0.0.0:0", "--allow-non-loopback"]);
        let err = match run_self_check(&bad) {
            Err(err) => err,
            Ok(()) => unreachable!("非回环 + 无凭证必须被判成不可交付"),
        };
        assert_eq!(err.code, EXIT_SELF_CHECK_FAILED);
        assert_ne!(err.code, EXIT_USAGE);
        assert_ne!(err.code, EXIT_IO);

        let ok_dir =
            std::env::temp_dir().join(format!("draftlink-self-check-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ok_dir);
        let good = config(&["--dir", &ok_dir.to_string_lossy()]);
        assert_eq!(run_self_check(&good), Ok(()));
        let _ = std::fs::remove_dir_all(&ok_dir);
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
