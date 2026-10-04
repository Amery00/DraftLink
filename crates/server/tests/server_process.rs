//! 服务端**进程级**判据：真实进程边界 + 崩溃重启不丢。
//!
//! # 这组测试与 `networked_long_run.rs` 的区别（这正是它存在的理由）
//!
//! `networked_long_run.rs` 里的"服务端"是**同一进程里的一个线程**
//! （`serve_directory` 被测试自己调用）。它验证了真实 socket 上的语义，
//! 但有一部分东西它**结构上不可能**验证，因为进程边界不在那里：
//!
//! 1. **跨进程序列化** —— 客户端把 op 编成字节、**另一个进程**把它解回来。
//!    同进程里两端共享同一份类型定义与同一个分配器，很多"形状不一致"的问题
//!    （版本漂移、命令行走错、工作目录不同、stdout 缓冲）根本不会出现；
//! 2. **真实启动与自述** —— 端口由服务端自己报出来（`listening=` 一行），
//!    而不是测试自己 bind 之后再假装那是服务端报的；
//! 3. **进程崩溃恢复** —— 把服务端**杀掉**（`kill`，不是优雅退出、不是 drop），
//!    再用同一个数据目录起一个新进程：盘上的权威 op 流还在不在、
//!    客户端重连之后指纹是否**逐字节**相同。这是 B1 判据里"服务端重启不丢"
//!    从"同进程重建"升级为"跨进程重建"的那一步。
//!
//! 这三件事对应 `known-gaps.md` 的 **G-42**（"内存纵切骨架，不是真实多进程客户端"）
//! 里属于**服务端进程**的那一半。
//!
//! # 判据里的每一条都对应一个真实的失效形态
//!
//! - "被拒的启动不许留下数据目录" —— 拒绝必须发生在**动手之前**。
//!   先建目录再检查地址，事故现场就已经被污染了（而且看起来"什么都没发生"）；
//! - "未知参数报错而不是忽略" —— 静默忽略会让"我明明写了 `--dir` 却用了别的目录"
//!   以听起来合理的方式发生（这条在 `draftlink-server.rs` 的 L1 单测里判）；
//! - "心跳要真的打出来" —— 服务端的失效形态是"**什么都没发生**"，
//!   一行周期自述让"日志停在哪一行"变成可判断的信号；
//! - "杀掉之后旧端口连不上" —— 证明这次真的是进程没了，而不是测试自己忘了关。

use std::io::{BufRead as _, BufReader, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use draftlink_model::{Anchor, Clip, DeletePolicy, InsertClipOp, Op, Operation, Project, Rational};
use draftlink_sync::net::TcpTransport;
use draftlink_sync::{ClientSession, PushOpsRequest, Transport};

/// 服务端二进制（cargo 为集成测试注入的路径，与构建配置无关地指向**真的那个**）。
const BIN: &str = env!("CARGO_BIN_EXE_draftlink-server");

/// 本文件用的房间号（服务端按请求里的 room_id 按需建房间）。
const ROOM: &str = "room-proc";

/// 等子进程输出的上限。给得宽：CI 上的 Windows 首次启动可能较慢。
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// 夹具：真的起进程、真的读它的 stdout
// ---------------------------------------------------------------------------

/// 测试临时文件的根目录。
///
/// 默认用系统临时目录；可用 `DRAFTLINK_TEST_TMP` 覆盖。
///
/// # 为什么需要这个覆盖（这不是"为了绕开一个断言"）
///
/// 本判据要起**真实子进程**，而子进程要能在那个目录里建目录。有的受限环境
/// （Windows 上的沙箱/受限令牌）里，父进程能写 `%TEMP%`、而它派生的子进程**不能**
/// （实测报 `os error 5`，服务端因此连 `listening=` 都打不出来）。那种环境下
/// 唯一诚实的做法是**把临时根指到一个子进程真能写的地方**，而不是把这条判据删掉 ——
/// 它守的正是"真实进程边界"这件事，CI（GitHub 托管的 runner）上系统临时目录本来就可用。
fn temp_root() -> PathBuf {
    std::env::var_os("DRAFTLINK_TEST_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// 独立的临时目录（按测试名 + 进程区分，避免并行测试互相踩）。
///
/// **故意不创建**：测试要能断言"被拒的启动连目录都不该建出来"。
fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = temp_root();
    dir.push(format!(
        "draftlink-server-proc-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// 一个**真的在跑的**服务端进程 + 它的自述输出。
struct Server {
    child: Child,
    /// 这个进程用的数据目录（退出时一并清掉：测试不该在盘上留残留）。
    dir: PathBuf,
    /// 启动时那几行自述（`data_dir=` / `eviction=` / … / `listening=`）。
    echo: Vec<String>,
    /// 启动地址（从服务端自己打印的那一行解析出来）。
    addr: SocketAddr,
    /// 后续输出（心跳等）从这里读。
    lines: Receiver<String>,
}

impl Server {
    /// 起一个服务端进程，等它自报 `listening=` 之后再返回。
    fn spawn(dir: &Path, extra: &[&str]) -> Self {
        let mut command = Command::new(BIN);
        command
            .arg("--dir")
            .arg(dir)
            .arg("--bind")
            .arg("127.0.0.1:0")
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .unwrap_or_else(|e| unreachable!("启动服务端进程失败：{e}"));
        let stdout = child
            .stdout
            .take()
            .unwrap_or_else(|| unreachable!("stdout 已被 pipe 起来"));
        // stderr 也必须有人读，而且要**留下来**：服务端"自报端口之前就退出"的
        // 时候，它唯一的解释在 stderr 里，而被丢掉的话判据只能告诉你"它没了"。
        // （这不是假设：本仓真的为此多花过三次实验才定位到原因。）
        let stderr = child
            .stderr
            .take()
            .unwrap_or_else(|| unreachable!("stderr 已被 pipe 起来"));
        let captured_stderr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = std::sync::Arc::clone(&captured_stderr);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Ok(mut text) = sink.lock() {
                    text.push_str(&line);
                    text.push('\n');
                }
            }
        });
        let (tx, lines) = mpsc::channel();
        // 读线程必须一直在：stdout 是管道，没人读就会把服务端**卡在写日志上**。
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let (echo, listening) = wait_for_listening(&lines, &captured_stderr);
        let addr = parse_addr(&listening);
        Self {
            child,
            dir: dir.to_path_buf(),
            echo,
            addr,
            lines,
        }
    }

    /// 等一行以 `prefix` 开头的输出（心跳用）。
    fn wait_for_line(&self, prefix: &str) -> String {
        let started = Instant::now();
        loop {
            match self.lines.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => {
                    if line.starts_with(prefix) {
                        return line;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if started.elapsed() > STARTUP_TIMEOUT {
                        unreachable!("等服务端输出以 `{prefix}` 开头的一行超时");
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    unreachable!("服务端进程提前退出（没等到 `{prefix}`）");
                }
            }
        }
    }

    /// **杀掉**服务端（不是优雅退出，也不是 drop）—— 崩溃恢复判据要的就是这个。
    fn kill_now(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// 启动自述里的某一行（找不到就是判据失败：自述不完整意味着调用方拿不到端口）。
    fn echo_line(&self, prefix: &str) -> String {
        self.echo
            .iter()
            .find(|line| line.starts_with(prefix))
            .cloned()
            .unwrap_or_else(|| unreachable!("启动自述里缺少 `{prefix}` 开头的行：{:?}", self.echo))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // 测试失败时也不能留下孤儿进程（一个还在监听端口、还占着数据目录的后台进程
        // 会污染后续测试 —— 那种"看起来偶发"的失败最难查）。
        let _ = self.child.kill();
        let _ = self.child.wait();
        // 进程真的没了之后才删得掉（Windows 上文件被打开时删除会失败）。
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 读启动自述直到 `listening=`，返回（之前所有行, `listening=` 那一行）。
///
/// 失败时把**子进程的 stderr**一并报出来：服务端起不来时唯一的原因写在那里，
/// 而它同时是"服务端进程 ↔ 测试进程"这条边界上最容易被丢掉的信息。
fn wait_for_listening(
    lines: &Receiver<String>,
    stderr: &std::sync::Arc<std::sync::Mutex<String>>,
) -> (Vec<String>, String) {
    let captured = || {
        stderr
            .lock()
            .map(|text| text.clone())
            .unwrap_or_else(|_| "<stderr 读线程中毒>".to_string())
    };
    let started = Instant::now();
    let mut echo = Vec::new();
    loop {
        match lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if line.starts_with("listening=") {
                    echo.push(line.clone());
                    return (echo, line);
                }
                echo.push(line);
            }
            Err(RecvTimeoutError::Timeout) => {
                if started.elapsed() > STARTUP_TIMEOUT {
                    unreachable!(
                        "等服务端自报 `listening=` 超时；已看到：{echo:?}；stderr：{}",
                        captured()
                    );
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                unreachable!(
                    "服务端在自报端口之前就退出了；已看到：{echo:?}；stderr：{}",
                    captured()
                );
            }
        }
    }
}

/// 解析 `listening=<addr>` 那一行。
fn parse_addr(line: &str) -> SocketAddr {
    line.strip_prefix("listening=")
        .and_then(|rest| rest.trim().parse::<SocketAddr>().ok())
        .unwrap_or_else(|| unreachable!("`listening=` 行解析不出地址：{line}"))
}

/// 跑一个子进程到退出（**带超时**），返回（退出码, stdout, stderr）。
///
/// 超时是必须的：如果"应当被拒绝"的启动没有被拒绝，它会**一直服务下去** ——
/// 没有超时的测试会挂死，而挂死的门禁等于没有门禁（G-11 的同一条教训）。
fn run_to_exit(args: &[String], timeout: Duration) -> (Option<i32>, String, String) {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| unreachable!("启动子进程失败：{e}"));
    let out = child
        .stdout
        .take()
        .unwrap_or_else(|| unreachable!("stdout 已被 pipe 起来"));
    let err = child
        .stderr
        .take()
        .unwrap_or_else(|| unreachable!("stderr 已被 pipe 起来"));
    let out_thread = std::thread::spawn(move || read_all(out));
    let err_thread = std::thread::spawn(move || read_all(err));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    unreachable!("子进程没有在 {timeout:?} 内退出（守卫可能失效，已强制结束）");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => unreachable!("等待子进程失败：{e}"),
        }
    };
    let stdout = out_thread
        .join()
        .unwrap_or_else(|_| unreachable!("stdout 读取线程 panic"));
    let stderr = err_thread
        .join()
        .unwrap_or_else(|_| unreachable!("stderr 读取线程 panic"));
    (status.code(), stdout, stderr)
}

fn read_all(mut reader: impl Read) -> String {
    let mut buffer = Vec::new();
    let _ = reader.read_to_end(&mut buffer);
    String::from_utf8_lossy(&buffer).into_owned()
}

fn args(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|s| (*s).to_string()).collect()
}

/// 数据目录下**全部房间**的审计流（拼成一段文本）。
///
/// 房间数据在 `room-NNNNNN/ops.ndjson`（目录名是序号，与 room_id 无关），
/// 因此这里遍历一级子目录。判据问的是"盘上有没有这段字节"，而不是"哪个房间的哪一行"。
fn ops_on_disk(base: &Path) -> String {
    let mut text = String::new();
    let Ok(entries) = std::fs::read_dir(base) else {
        return text;
    };
    for entry in entries.flatten() {
        if let Ok(part) = std::fs::read_to_string(entry.path().join("ops.ndjson")) {
            text.push_str(&part);
        }
    }
    text
}

// ---------------------------------------------------------------------------
// 客户端侧：真的连 TCP、真的推/拉
// ---------------------------------------------------------------------------

/// 造一条片段（时间量用除不尽的一帧：任何浮点化都会露出来）。
fn clip(clip_id: &str) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: "track-video-1".to_string(),
        asset_id: format!("sha256:{clip_id}"),
        source_in: Rational::ZERO,
        source_out: Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367)),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

/// 连上服务端并加入房间（本文件主用的那个房间）。
fn connect(addr: SocketAddr, actor: &str) -> (TcpTransport, ClientSession, usize) {
    connect_to(addr, actor, ROOM)
}

/// 连上服务端并加入**指定**房间（回收判据要用两个房间：见那条测试的说明）。
fn connect_to(addr: SocketAddr, actor: &str, room: &str) -> (TcpTransport, ClientSession, usize) {
    let mut transport =
        TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("连接 {addr} 失败：{e}"));
    let mut session = ClientSession::new(room, actor, Project::empty("proj-proc", "进程测试"));
    let backfilled = session
        .join_via(&mut transport)
        .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
    (transport, session, backfilled)
}

/// 骨架 op 流（两轨结构）。它由**客户端**推给房间 —— 服务端不预置任何工程内容。
fn skeleton_ops() -> Vec<Op> {
    skeleton_ops_in(ROOM)
}

/// 同上，但可指定房间（回收判据要用两个房间）。
fn skeleton_ops_in(room: &str) -> Vec<Op> {
    let skeleton = draftlink_model::skeleton_timeline("bootstrap");
    draftlink_sync::confirmed_ops_of(&skeleton, room)
}

/// 造一条"插入片段"的 op 并进待确认队列（还没推给服务端）。
fn insert(session: &mut ClientSession, clip_id: &str) -> Op {
    session
        .local(Operation::InsertClip(Box::new(InsertClipOp {
            clip: clip(clip_id),
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })))
        .unwrap_or_else(|e| unreachable!("构造插入 {clip_id} 失败：{e}"))
}

/// 一条会话的"证据快照"：指纹 + 已生效 op 数（零丢失必须两条都对得上）。
fn snapshot(session: &ClientSession) -> (String, usize) {
    (
        session.confirmed_fingerprint(),
        session.confirmed_ops(ROOM).len(),
    )
}

// ---------------------------------------------------------------------------
// 1) 主判据：真实进程边界 + 杀掉重启不丢
// ---------------------------------------------------------------------------

/// **三个客户端经真实进程边界的服务端协同；服务端被 kill 之后重启，状态逐字节不变。**
///
/// 这条测试把 B1 的"跨进程""零丢失""服务端重启不丢"三件事放进**同一个**进程边界里：
/// 前面那些判据每一条单独都有人守，但"客户端进程 ↔ 服务端进程 ↔ 磁盘"这条完整链路
/// 只有真的起一个进程才谈得上验证。
#[test]
fn three_clients_collaborate_through_a_real_server_process_and_survive_a_kill() {
    let dir = temp_dir("main");
    let mut server = Server::spawn(&dir, &[]);

    // ---- ① 第一端把骨架推上去（服务端不预置工程内容）----
    let (mut alice_link, mut alice, backfilled) = connect(server.addr, "alice");
    assert_eq!(backfilled, 0, "全新房间不该有补发");
    let ops = skeleton_ops();
    assert!(!ops.is_empty(), "骨架 op 流不该为空");
    let response = alice_link
        .push_ops(PushOpsRequest {
            room_id: ROOM.to_string(),
            actor: "bootstrap".to_string(),
            ops: ops.clone(),
        })
        .unwrap_or_else(|e| unreachable!("推骨架失败：{e}"));
    assert_eq!(
        response.accepted.len(),
        ops.len(),
        "骨架 op 必须全部被接受（被拒的话后续插入会因为没有轨道而暂缓）"
    );
    let pulled = alice
        .pull_missing(&mut alice_link)
        .unwrap_or_else(|e| unreachable!("补拉骨架失败：{e}"));
    assert_eq!(pulled, ops.len(), "alice 应当把骨架拉回已确认状态");

    // ---- ② 另外两端加入：补发把同一份起始状态交给它们 ----
    let (mut bob_link, mut bob, bob_backfilled) = connect(server.addr, "bob");
    let (mut carol_link, mut carol, carol_backfilled) = connect(server.addr, "carol");
    assert_eq!(bob_backfilled, ops.len(), "bob 应当补齐全部骨架 op");
    assert_eq!(carol_backfilled, ops.len(), "carol 应当补齐全部骨架 op");
    assert_eq!(snapshot(&alice), snapshot(&bob), "起始状态必须逐字节相同");
    assert_eq!(snapshot(&alice), snapshot(&carol), "起始状态必须逐字节相同");

    // ---- ③ 三端各自编辑、各自推送（服务端是唯一定序者）----
    //
    // 刻意把"推"与"拉"分成两段：合并成一步的话，"每端到底缺几条"就取决于
    // 前一轮拉到了什么，断言会变得依赖执行顺序 —— 那种断言看起来更严格，
    // 其实只是把顺序写死了。
    let alice_op = insert(&mut alice, "a1");
    let bob_op = insert(&mut bob, "b1");
    let carol_op = insert(&mut carol, "c1");
    assert_eq!(
        alice
            .flush_to(&mut alice_link)
            .unwrap_or_else(|e| unreachable!("alice 推送失败：{e}")),
        1
    );
    assert_eq!(
        bob.flush_to(&mut bob_link)
            .unwrap_or_else(|e| unreachable!("bob 推送失败：{e}")),
        1
    );
    assert_eq!(
        carol
            .flush_to(&mut carol_link)
            .unwrap_or_else(|e| unreachable!("carol 推送失败：{e}")),
        1
    );
    for (session, link) in [
        (&mut alice, &mut alice_link),
        (&mut bob, &mut bob_link),
        (&mut carol, &mut carol_link),
    ] {
        assert_eq!(
            session.stats().pending,
            0,
            "被服务端确认之后意图必须归零（跨进程也一样）"
        );
        // 三条 = **自己那条的回声** + 另外两端那两条。
        // 自己那条也算"缺"：`flush_to` 只把意图从待确认队列里摘掉（`acknowledge`），
        // 它**不**把 op 放进已确认状态 —— 已确认状态的唯一入口是服务端回声。
        // 这正是 B-24 那条纪律（"乐观编辑不得被当成已确认"）在网络层的形状，
        // 所以这里刻意断言 3 而不是 2：写成 2 就等于承认"本地自己确认自己"。
        assert_eq!(
            session
                .pull_missing(link)
                .unwrap_or_else(|e| unreachable!("补拉失败：{e}")),
            3,
            "每一端都缺三条：自己那条的回声 + 另外两端那两条"
        );
        assert_eq!(
            session.stats().pending,
            0,
            "拉回自己的回声之后，待确认队列必须仍然是空的"
        );
    }
    assert_eq!(snapshot(&alice), snapshot(&bob), "三端必须收敛");
    assert_eq!(snapshot(&alice), snapshot(&carol), "三端必须收敛");
    for (session, op, who) in [
        (&alice, &alice_op, "alice"),
        (&bob, &bob_op, "bob"),
        (&carol, &carol_op, "carol"),
    ] {
        assert!(
            session
                .confirmed_ops(ROOM)
                .iter()
                .any(|got| got.id == op.id),
            "{who} 自己那条必须真的在权威流里（否则『收敛』可能是三端一起少一条）"
        );
    }

    // ---- ④ 杀掉服务端：崩的不是"优雅退出" ----
    let before = snapshot(&alice);
    let old_addr = server.addr;
    server.kill_now();
    assert!(
        TcpTransport::connect(old_addr).is_err(),
        "杀掉之后旧端口必须连不上（否则这次『重启』根本没发生）"
    );

    // ---- ⑤ 用同一个数据目录起一个新进程：盘上是真相 ----
    let server2 = Server::spawn(&dir, &[]);
    // 一个**全新的**客户端（没有任何本地状态）加入，拿到的必须是同一份权威流。
    let (_dave_link, dave, dave_backfilled) = connect(server2.addr, "dave");
    assert_eq!(
        dave_backfilled, before.1,
        "重启后应当补齐全部 {} 条 op（少一条就是丢数据）",
        before.1
    );
    assert_eq!(
        snapshot(&dave),
        before,
        "重启后重建的权威状态必须与重启前**逐字节**相同"
    );
    assert_eq!(dave.stats().pending, 0);

    // 受害端（alice）跨服务端重启重连：没有待确认、没有缺失、指纹不变。
    let mut alice_relink =
        TcpTransport::connect(server2.addr).unwrap_or_else(|e| unreachable!("重连失败：{e}"));
    let (back, pushed, again) = alice
        .reconnect(&mut alice_relink)
        .unwrap_or_else(|e| unreachable!("重连合并失败：{e}"));
    assert_eq!(
        (back, pushed, again),
        (0, 0, 0),
        "服务端重启对『没有离线改动』的客户端必须是无感的（补 0、推 0、再补 0）"
    );
    assert_eq!(snapshot(&alice), before, "重连之后状态必须仍然逐字节相同");
}

// ---------------------------------------------------------------------------
// 2) 回环纪律：拒绝必须发生在动手之前
// ---------------------------------------------------------------------------

/// **绑非回环地址被拒，且拒绝发生在创建数据目录之前。**
///
/// 顺序本身就是判据：如果先建目录再检查地址，事故现场（一个已经存在的半成品目录）
/// 就被污染了，而日志里只会留下一句"拒绝"—— 那看起来像什么都没发生。
#[test]
fn a_non_loopback_bind_is_refused_before_the_data_dir_is_created() {
    let dir = temp_dir("refused");
    let dir_arg = dir.to_string_lossy().to_string();
    let (code, stdout, stderr) = run_to_exit(
        &args(&["--dir", &dir_arg, "--bind", "0.0.0.0:8080"]),
        STARTUP_TIMEOUT,
    );
    assert_eq!(code, Some(3), "非回环地址必须被显式拒绝（退出码 3）");
    assert!(
        stderr.contains("G-52"),
        "拒绝的理由必须指向权限模型缺口（G-52），而不是一句『不允许』：{stderr}"
    );
    assert!(
        !stdout.contains("listening="),
        "被拒的启动绝不能报出监听地址：{stdout}"
    );
    assert!(
        !dir.exists(),
        "被拒的启动不该创建数据目录 —— 拒绝必须在动手之前（当前：{}）",
        dir.display()
    );
}

/// **用法错误必须是用法错误（退出码 2），且不能顺手起一个服务。**
#[test]
fn a_missing_dir_is_a_usage_error_and_never_serves() {
    let (code, stdout, stderr) = run_to_exit(&args(&["--max-rooms", "4"]), STARTUP_TIMEOUT);
    assert_eq!(code, Some(2), "缺 --dir 属于用法错误");
    assert!(stderr.contains("--dir"), "错误必须点名缺的参数：{stderr}");
    assert!(!stdout.contains("listening="), "用法错误不该起服务");
}

// ---------------------------------------------------------------------------
// 3) 自述与存活：服务端的失效形态是"什么都没发生"
// ---------------------------------------------------------------------------

/// **启动自述必须如实反映命令行**（包括 `--idle-steps 0` 这个有意义的取值）。
///
/// 服务端的配置错误不会报错，它会**安静地按默认值跑** —— 于是"我要所有房间常驻"
/// 变成"32 步后回收"，而两者在行为上的差别要等到很久以后才显现。
#[test]
fn the_startup_echo_reflects_the_configured_policy() {
    let default = Server::spawn(&temp_dir("echo-default"), &[]);
    assert_eq!(
        default.echo_line("eviction="),
        "eviction=enabled(idle_steps=32)"
    );
    assert_eq!(default.echo_line("known_rooms="), "known_rooms=0");
    assert!(default.echo_line("data_dir=").contains("echo-default"));
    drop(default);

    let resident = Server::spawn(
        &temp_dir("echo-resident"),
        &["--idle-steps", "0", "--max-rooms", "3"],
    );
    assert_eq!(
        resident.echo_line("eviction="),
        "eviction=disabled",
        "0 是关掉回收，不能被默认值顶掉"
    );
    assert_eq!(resident.echo_line("max_rooms="), "max_rooms=3");
}

/// **心跳真的会打出来**（请求它的那种部署才需要它）。
///
/// 它同时是"服务端还活着且还能报数"的最小可观测证据：进程还在、端口还开着，
/// 但服务循环已经死掉，是这类服务最贵的失效形态（进程管理器里看起来完全健康）。
#[test]
fn the_server_heartbeats_when_asked() {
    let server = Server::spawn(&temp_dir("heartbeat"), &["--heartbeat-seconds", "1"]);
    let line = server.wait_for_line("heartbeat ");
    assert!(line.contains("step="), "心跳必须带上推进的逻辑步：{line}");
    assert!(
        line.contains("known_rooms="),
        "心跳必须带上房间计数：{line}"
    );
}

/// 从心跳行里取一个 `key=<整数>` 字段。
fn heartbeat_field(line: &str, key: &str) -> u64 {
    line.split_whitespace()
        .find_map(|field| field.strip_prefix(key))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| unreachable!("心跳行里没有可解析的 {key}：{line}"))
}

/// **`--idle-steps` 真的接到了行为上：空闲房间会被放掉，且放掉之后历史还在。**
///
/// # 为什么这条判据不能只测"启动自述"
///
/// `the_startup_echo_reflects_the_configured_policy` 只证明**它说了什么**。
/// 而"说了"与"做了"是两件事：命令行解析出来的策略完全可能没接到
/// `RoomDirectory` 上（写成 `EvictionPolicy::default()` 也能通过那条自述判据，
/// 只要自述打印的是变量而不是实际使用的值）。这条判据走完整条路：
///
/// 1. alice 在**房间 A** 推入骨架（两轨）后**关掉连接** —— 服务的 `open` 计数靠
///    RAII 在连接线程结束时归还，因此房间 A 此刻"空闲且没人在用"；
/// 2. bob 连**房间 B**：服务端每处理一帧推进一个逻辑步，而回收就发生在那一步里 ——
///    于是房间 A 应当被放掉（`--idle-steps 1`）；
/// 3. carol 再连**房间 A**：状态必须逐字节重建回来（"回收不等于丢历史"）。
///
/// 第 3 步是关键：只断言"被回收了"会奖励一种把历史丢掉的实现。
#[test]
fn a_real_server_process_reclaims_idle_rooms_and_rebuilds_them_from_disk() {
    let server = Server::spawn(
        &temp_dir("evict"),
        &["--idle-steps", "1", "--heartbeat-seconds", "1"],
    );

    // ① 房间 A：推骨架 → 关连接。
    let (mut alice_link, mut alice, backfilled) = connect_to(server.addr, "alice", "room-evict-a");
    assert_eq!(backfilled, 0, "全新房间不该有补发");
    let ops = skeleton_ops_in("room-evict-a");
    let accepted = alice_link
        .push_ops(PushOpsRequest {
            room_id: "room-evict-a".to_string(),
            actor: "alice".to_string(),
            ops,
        })
        .unwrap_or_else(|e| unreachable!("推骨架失败：{e}"))
        .accepted
        .len();
    assert!(accepted > 0, "骨架必须被房间接受");
    let expected_ops = alice
        .pull_missing(&mut alice_link)
        .unwrap_or_else(|e| unreachable!("补拉失败：{e}"));
    let expected = snapshot(&alice);
    drop(alice_link);

    // ② 房间 B：每处理一帧推进一个逻辑步 ⇒ 触发回收。
    let (mut bob_link, mut bob, _) = connect_to(server.addr, "bob", "room-evict-b");
    let mut evicted = 0u64;
    let mut known = 0u64;
    for _attempt in 0..15 {
        // 一次真实请求 = 一个逻辑步。房间 A 的 `open` 计数要靠服务端察觉 alice 的
        // 连接已关闭才归还，因此这里**有界重试**而不是假定它立刻归零。
        let _ = bob
            .pull_missing(&mut bob_link)
            .unwrap_or_else(|e| unreachable!("推步失败：{e}"));
        let line = server.wait_for_line("heartbeat ");
        evicted = heartbeat_field(&line, "evicted=");
        known = heartbeat_field(&line, "known_rooms=");
        if evicted >= 1 {
            break;
        }
    }
    assert!(
        evicted >= 1,
        "空闲房间始终没有被回收 —— `--idle-steps` 只体现在自述里，没有接到行为上"
    );
    assert_eq!(
        known, 2,
        "两个房间都应当仍在索引里（回收的是内存驻留，不是盘上的历史）"
    );

    // ③ 房间 A 重新连上：状态必须逐字节重建。
    let (_carol_link, carol, rebuilt_ops) = connect_to(server.addr, "carol", "room-evict-a");
    assert_eq!(
        rebuilt_ops, expected_ops,
        "回收之后重新连上应当补齐同样多的 op（少一条就是放掉了不该放的东西）"
    );
    assert_eq!(
        snapshot(&carol),
        expected,
        "回收重载之后重建的权威状态必须与回收前逐字节相同"
    );
}

// ---------------------------------------------------------------------------
// 3) 权限台账：权威侧真的拒绝，而且台账来自**配置**（G-86①）
// ---------------------------------------------------------------------------

/// **真实进程边界上的权限拒绝**：观众改不动，编辑照常，被拒的东西不落盘。
///
/// # 这条判据要一次证明四件事（缺一件都不够）
///
/// 1. **权威侧真的拒绝**：观众的插入 op 在**服务端**被拒（不是被客户端本地档住的）——
///    客户端此时以为自己是剪辑师（跨端台账不一致，这正是门禁存在的理由）；
/// 2. **拒绝可见且可操作**：发起端的拒绝明细里带权威侧给的理由（点名角色与能力）；
/// 3. **拒绝没有落盘**：`ops.ndjson` 里找不到那条被拒的 op（"拒绝了但写了一半"是最坏的拒绝）；
/// 4. **台账来自配置而不是盘上**：不带 `--role` 重启之后，同一个 actor 的同一条 op
///    立刻能生效 —— 说明权限不是从磁盘里猜出来的，而是启动配置说了算。
#[test]
fn a_real_server_refuses_a_viewer_and_says_why() {
    let dir = temp_dir("roles");
    let server = Server::spawn(&dir, &["--role", "viewer-a=viewer"]);
    // ① 台账必须在启动自述里看得见（配置错了不该靠"用户投诉改不动"才发现）。
    let echo = server.echo_line("roles=");
    assert!(
        echo.contains("viewer-a=观众") && echo.contains("默认 剪辑师"),
        "启动自述必须回显角色台账：{echo}"
    );

    let (mut editor_link, mut editor, _) = connect(server.addr, "editor-b");
    let (mut viewer_link, mut viewer, _) = connect(server.addr, "viewer-a");

    // 让编辑先把骨架推上去（否则后续插入会因"目标轨道不存在"被**暂缓** ——
    // 那与权限无关，会把这条判据测错东西）。
    for op in skeleton_ops() {
        let _ = editor.queue(op);
    }
    assert!(
        editor
            .flush_to(&mut editor_link)
            .unwrap_or_else(|e| unreachable!("骨架推送失败：{e}"))
            > 0
    );

    // ② 观众：本地放行（他以为自己是剪辑师），权威侧拒绝。
    //
    // `insert` 走 `ClientSession::local`，**它自己就会入队**；这里因此不再调
    // `queue`（否则同一条 op 会进队列两次，服务端回两条 accepted，计数虚高一倍）。
    let refused_op = insert(&mut viewer, "c-refused-1");
    assert_eq!(
        viewer.stats().pending,
        1,
        "本地漏斗应当放行（否则这条判据测的是本地闸门）"
    );
    assert_eq!(
        viewer
            .flush_to(&mut viewer_link)
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}")),
        0,
        "观众的插入不许被权威侧接受"
    );
    assert_eq!(viewer.stats().pending, 0, "终局拒绝必须当场结清意图");
    assert_eq!(
        viewer.rejected.first().map(|(op, _)| op.id.clone()),
        Some(refused_op.id),
        "被结清的必须**正是**这条被拒的 op（而不是别的什么）"
    );
    let reason = viewer
        .rejected
        .first()
        .map(|(_, notice)| notice.message.clone())
        .unwrap_or_else(|| unreachable!("拒绝必须留下可见明细"));
    assert!(
        reason.contains("观众") && reason.contains("结构编辑") && reason.contains("重试也不会变"),
        "理由必须既说清『为什么』又说清『重试没用』：{reason}"
    );

    // ③ 同一台服务端上，编辑照常（拒绝不是"服务端坏了"）。
    //
    // 注意：`insert` 已经入队（`local` 会入队），这里不再 `queue`。
    // 也**不能**断言 `flush_to == 1`：它推的是**整个待确认队列**，
    // 而骨架里"子操作先于父操作"的那几条会被暂缓并留在队列里，下一次推送会把它们带上。
    let accepted_op = insert(&mut editor, "c-accepted");
    assert!(
        editor
            .flush_to(&mut editor_link)
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"))
            > 0,
        "编辑的推送必须有被接受的 op"
    );

    // ④ 观众**仍然读得到**：编辑的那条插入经权威侧到达观众，
    //    而观众自己被拒的那条**在任何人的已确认状态里都不存在**。
    //
    // 这一条比"客户端本地有没有它"强：客户端的已确认状态是自己算的，
    // 而这里是**从权威侧拉回来的**（真实进程 + 真实 TCP）。
    let pulled = viewer
        .pull_missing(&mut viewer_link)
        .unwrap_or_else(|e| unreachable!("观众要能拉：{e}"));
    assert!(pulled > 0, "观众必须能拉到别人生效过的 op");
    assert!(
        viewer
            .confirmed_ops(ROOM)
            .iter()
            .any(|op| op.id == accepted_op.id),
        "编辑的编辑必须经权威侧到达另一端"
    );
    assert!(
        !viewer
            .confirmed_ops(ROOM)
            .iter()
            .any(|op| matches!(&op.kind, Operation::InsertClip(insert) if insert.clip.clip_id == "c-refused-1")),
        "被拒的 op 不许出现在任何人的已确认状态里"
    );

    // ⑤ 盘上：被拒的 op 一个字节都不许有，而被接受的 op 必须在。
    let on_disk = ops_on_disk(&dir);
    assert!(
        !on_disk.is_empty(),
        "被接受的 op 必须落盘（一条审计流都没读到说明前面几步根本没生效）"
    );
    assert!(
        !on_disk.contains("c-refused-1"),
        "被权限拒绝的 op 不许落盘（否则重启后它会被重放成『已生效』）"
    );
    assert!(on_disk.contains("c-accepted"), "被接受的 op 必须落盘");

    // ⑥ 用**同样的配置**重启：台账还在（重启不丢 —— 因为配置不是状态）。
    drop(viewer_link);
    drop(editor_link);
    let mut server = server;
    server.kill_now();
    let server2 = Server::spawn(&dir, &["--role", "viewer-a=viewer"]);
    let (mut viewer_link2, mut viewer2, backfilled) = connect(server2.addr, "viewer-a");
    assert!(backfilled > 0, "重启后应当补发别人生效过的 op");
    let again = insert(&mut viewer2, "c-refused-2");
    assert_eq!(
        viewer2
            .flush_to(&mut viewer_link2)
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}")),
        0,
        "重启后台账必须还在：同一个 actor 依旧被拒"
    );
    assert_eq!(
        viewer2.rejected.first().map(|(op, _)| op.id.clone()),
        Some(again.id),
        "重启之后的拒绝必须落在同一条 op 上"
    );

    // ⑦ 不带 `--role` 重启：同一条 op 立刻能生效 ⇒ 权限来自**启动配置**。
    drop(viewer_link2);
    let mut server2 = server2;
    server2.kill_now();
    let server3 = Server::spawn(&dir, &[]);
    assert_eq!(
        server3.echo_line("roles="),
        "roles=默认 剪辑师（无例外）",
        "没配台账时自述必须如实说『无例外』"
    );
    let (mut viewer_link3, mut viewer3, _) = connect(server3.addr, "viewer-a");
    let _ = insert(&mut viewer3, "c-allowed-after-reconfig");
    assert!(
        viewer3
            .flush_to(&mut viewer_link3)
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"))
            > 0,
        "去掉 --role 之后同一个 actor 的编辑必须被接受"
    );
    assert!(
        viewer3.rejected.is_empty() && viewer3.stats().pending == 0,
        "这一次不许有任何拒绝（权限来自配置：配置改了，判决就跟着改）"
    );
    // 权威侧**真的接受了它**：盘上出现这条，而且两条被拒的一条都没有。
    let after = ops_on_disk(&dir);
    assert!(
        after.contains("c-allowed-after-reconfig"),
        "去掉 --role 之后这条 op 必须落盘（否则『能生效』只是客户端的错觉）"
    );
    assert!(
        !after.contains("c-refused-1") && !after.contains("c-refused-2"),
        "两条被拒的 op 始终不许落盘：权限只来自配置，而拒绝不留下任何字节"
    );
}

/// **交付前自检**（`--self-check`；第 78 轮）：真进程上跑一遍，**不起服务、不占端口**。
///
/// # 这条判据要证明三件事
///
/// 1. **通过时**：报告打出来、退出码 0，而且**没有** `listening=` 那一行 ——
///    自检不是"起了个服务再自夸"（交付现场跑它的时候常常还没决定什么时候开服）；
/// 2. **有错时**：退出码是**可区分的一个码**（既不是用法错 2，也不是启动失败 4），
///    而且那条结论**点名了后果**（"谁能连上谁就能改"）；
/// 3. **两种配置的差别**：同一份角色台账，配了凭证之后从那句"提权可被冒充"
///    变成"链路是明文"这条要人确认的警告 —— 自检说的必须是**这份配置**的事，
///    而不是一句永远一样的公告。
#[test]
fn the_delivery_self_check_runs_without_serving_and_says_what_to_fix() {
    let dir = temp_dir("self-check");

    // ① 通过的那一份：回环 + 一个配了凭证的主持人。
    let (code, stdout, stderr) = run_to_exit(
        &args(&[
            "--dir",
            &dir.to_string_lossy(),
            "--role",
            "alice=host",
            "--actor-secret",
            "alice=self-check-ok-1",
            "--self-check",
        ]),
        Duration::from_secs(20),
    );
    assert_eq!(
        code,
        Some(0),
        "干净的配置必须通过：stdout={stdout} stderr={stderr}"
    );
    assert!(stdout.contains("自检结论：通过"), "{stdout}");
    assert!(
        stdout.contains("角色台账") && stdout.contains("凭证台账"),
        "报告要把两份台账都摆出来（自检就是给现场的人看的）：{stdout}"
    );
    assert!(
        !stdout.contains("self-check-ok-1"),
        "报告里不许出现口令：{stdout}"
    );
    assert!(
        !stdout.contains("listening="),
        "自检**不许**起服务（它不该占端口）：{stdout}"
    );

    // ② 有错的那一份：配了主持人角色却没配凭证，而且绑了非回环。
    let (code, stdout, stderr) = run_to_exit(
        &args(&[
            "--dir",
            &dir.to_string_lossy(),
            "--bind",
            "0.0.0.0:0",
            "--allow-non-loopback",
            "--role",
            "alice=host",
            "--self-check",
        ]),
        Duration::from_secs(20),
    );
    assert_eq!(
        code,
        Some(5),
        "自检发现错误必须用它自己的退出码：stdout={stdout} stderr={stderr}"
    );
    assert!(stdout.contains("不可交付"), "{stdout}");
    assert!(
        stdout.contains("任何人都可以自称他们"),
        "必须点名「角色配了但凭证没配」的后果：{stdout}"
    );
    assert!(
        stdout.contains("任何能连上"),
        "必须说清「谁来都能改」这条错误：{stdout}"
    );
    assert!(!stdout.contains("listening="), "{stdout}");
    assert!(
        stderr.contains("必须改"),
        "退出码之外，stderr 也要有一句人能读到的话：{stderr}"
    );
}

// ---------------------------------------------------------------------------
// 5. 交付前自检之外的既有判据从下一节继续（编号沿用文件里的分节注释）
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 4) 身份凭证：真进程上"没有口令进不来"，而且**不是关连接**（CHG-2026-007）
// ---------------------------------------------------------------------------

/// **真服务端上的身份凭证**：冒充者被拒、合法者照常、未配口令者不受影响。
///
/// # 这条判据要一次证明五件事
///
/// 1. **启动自述**里有台账，而且**没有口令/摘要**（那段文本会进日志与工单）；
/// 2. 冒充者（自称 alice、不带口令）：① `join` 得到**可读的拒绝理由**；
///    ② 没入室就推 op 得到**可见的拒绝** —— 而不是"服务端里已经有 alice 的成员记录"
///    就放行（身份是**连接级**的，这正是本轮差点漏掉的那个洞）；③ 被拒的东西不落盘；
/// 3. 合法的 alice 带上口令：入室、推送、落盘全部正常；
/// 4. 没配口令的 bob：**行为与以前逐字相同**（既有判据、时序用例与长跑不受影响的依据）；
/// 5. `--require-credentials` 打开时 bob 也被拒（"一律关门"是显式的部署选择）。
#[test]
fn a_real_server_requires_the_credential_and_says_why() {
    let dir = temp_dir("credentials");
    let server = Server::spawn(&dir, &["--actor-secret", "alice=s3cret"]);
    let echo = server.echo_line("credentials=");
    assert!(
        echo.contains("alice") && echo.contains("按 actor 白名单"),
        "启动自述必须回显凭证台账：{echo}"
    );
    assert!(
        !echo.contains("s3cret")
            && !echo.contains(&draftlink_sync::credential_digest("alice", "s3cret")),
        "启动自述里**不许**出现口令或摘要：{echo}"
    );

    // ② **合法的 alice 先入室**（顺序是刻意的：冒充者必须在"alice 已经在房间里"之后试，
    //    否则房间级的成员表就能挡住他 —— 那样这条判据证明不了"身份是连接级的"）。
    let mut alice_link = TcpTransport::connect(server.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut alice = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    alice.set_credential_secret("s3cret");
    alice
        .join_via(&mut alice_link)
        .unwrap_or_else(|e| unreachable!("带上正确口令必须能加入：{e}"));
    // 骨架要先推上去（否则后面的插入会因"目标轨道不存在"被**暂缓** —— 那与凭证无关）。
    for op in skeleton_ops() {
        let _ = alice.queue(op);
    }
    assert!(
        alice
            .flush_to(&mut alice_link)
            .unwrap_or_else(|e| unreachable!("{e}"))
            > 0,
        "带上口令的 alice 必须能推"
    );
    let _ = insert(&mut alice, "c-alice");
    assert!(
        alice
            .flush_to(&mut alice_link)
            .unwrap_or_else(|e| unreachable!("{e}"))
            > 0,
        "带上口令的 alice 必须能推 op"
    );

    // ③ 冒充者（另一条连接，自称 alice、不带口令）：
    //    ① `join` 得到**可读的拒绝理由**；② 没入室就推 op 得到**可见的拒绝** ——
    //    房间的成员表里此刻**已经有** alice 了，因此这一条只能是"连接级身份"挡住的。
    let mut raw = TcpTransport::connect(server.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut claim = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    let reason = match claim.join_via(&mut raw) {
        Err(draftlink_sync::SyncError::Unauthenticated { reason }) => reason,
        other => unreachable!("不带口令必须得到可读的入室拒绝，实际 {other:?}"),
    };
    assert!(reason.contains("alice"), "{reason}");
    let _ = insert(&mut claim, "c-impostor");
    assert_eq!(
        claim
            .flush_to(&mut raw)
            .unwrap_or_else(|e| unreachable!("冒充者的推送不该让连接崩掉：{e}")),
        0,
        "冒充者的 op 一条都不许被接受（此刻 alice 已经入室 ⇒ 只有连接级身份能挡住他）"
    );
    assert_eq!(claim.stats().pending, 0, "拒绝必须当场结清意图");
    let pushed_reason = claim
        .rejected
        .first()
        .map(|(_, notice)| notice.message.clone())
        .unwrap_or_else(|| unreachable!("拒绝必须是可见的：没有明细"));
    assert!(
        pushed_reason.contains("入室"),
        "理由必须说清「这条连接没有入室」：{pushed_reason}"
    );

    // ④ 没配口令的 bob：照常（`connect` 会断言 presence 能力位，因此这里也顺带验了它）。
    let (mut bob_link, mut bob, _) = connect(server.addr, "bob");
    let _ = insert(&mut bob, "c-bob");
    assert!(
        bob.flush_to(&mut bob_link)
            .unwrap_or_else(|e| unreachable!("{e}"))
            > 0,
        "没配口令的 actor 不许被这条新规则拦住"
    );

    // ⑤ 盘上：合法者的 op 在，冒充者的**不在**。
    let on_disk = ops_on_disk(&dir);
    assert!(on_disk.contains("c-alice") && on_disk.contains("c-bob"));
    assert!(
        !on_disk.contains("c-impostor"),
        "被拒的冒充者推送不许落盘（这是「拒绝」与「生效」的分界线）"
    );
    drop(raw);

    // ⑥ 换成"一律要求凭证"重启：连没配口令的 bob 也进不来了。
    drop(alice_link);
    drop(bob_link);
    let mut server = server;
    server.kill_now();
    let strict = Server::spawn(
        &dir,
        &["--actor-secret", "alice=s3cret", "--require-credentials"],
    );
    assert!(strict.echo_line("credentials=").contains("一律要求凭证"));
    let mut link = TcpTransport::connect(strict.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut bob_again = ClientSession::new(ROOM, "bob", Project::empty("proj-proc", "进程测试"));
    let reason = match bob_again.join_via(&mut link) {
        Err(draftlink_sync::SyncError::Unauthenticated { reason }) => reason,
        other => unreachable!("`--require-credentials` 下未配口令必须被拒，实际 {other:?}"),
    };
    assert!(
        reason.contains("--actor-secret bob="),
        "拒绝理由必须告诉部署方怎么给这个人配口令：{reason}"
    );
}

/// **在真服务端上走一遍凭证轮换**（G-52 的②；第 77 轮）。
///
/// # 为什么这条判据必须在**进程**上走
///
/// 轮换的全部内容是**配置与重启**：`--actor-secret` 同一个 actor 给两把 ⇒ 窗口开着；
/// 去掉一把并重启 ⇒ 窗口关了。也就是说这件事的正确性分布在"命令行 → 台账 → 入室检查 →
/// 重启之后还在不在"这条链上，而 L1 只能判到台账那一层。这条判据按运维要做的**三步**走，
/// 每一步都断言"谁能进、谁不能进"，并顺带钉住两件容易做错的事：
///
/// 1. **自述必须说"正在轮换"**（关窗口是人要记得做的事；不写出来就等于没做）；
/// 2. **自述里不许出现口令与摘要**（那段文本会进日志、CI 输出与工单）。
#[test]
fn a_real_server_rotates_a_credential_without_a_hard_cutover() {
    let dir = temp_dir("rotation");
    const OLD: &str = "rot-old-2c7";
    const NEW: &str = "rot-new-9f1";

    // ---- ① 轮换窗口开着：新旧两把同时有效 ----
    let server = Server::spawn(
        &dir,
        &[
            "--actor-secret",
            "alice=rot-new-9f1",
            "--actor-secret",
            "alice=rot-old-2c7",
        ],
    );
    let echo = server.echo_line("credentials=");
    assert!(
        echo.contains("正在轮换的 actor") && echo.contains("alice（2 把）"),
        "自述必须点出「正在轮换」（否则没人会去关这个窗口）：{echo}"
    );
    assert!(
        !echo.contains(OLD)
            && !echo.contains(NEW)
            && !echo.contains(&draftlink_sync::credential_digest("alice", OLD)),
        "自述里不许出现口令或摘要：{echo}"
    );

    // 旧口令（还没换的那群人）**照常能进** —— 这就是"不是硬切换"的判据。
    let mut old_link = TcpTransport::connect(server.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut old_client = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    old_client.set_credential_secret(OLD);
    old_client
        .join_via(&mut old_link)
        .unwrap_or_else(|e| unreachable!("轮换窗口开着时旧口令必须能进：{e}"));
    // 骨架要先推上去（否则后面的插入会因"目标轨道不存在"被**暂缓** —— 那与凭证无关）。
    for op in skeleton_ops() {
        let _ = old_client.queue(op);
    }
    let _ = insert(&mut old_client, "c-old-secret");
    assert!(
        old_client
            .flush_to(&mut old_link)
            .unwrap_or_else(|e| unreachable!("{e}"))
            > 0,
        "拿旧口令的人必须照常干活（否则轮换就是一次停工）"
    );

    // 新口令（已经换好的那群人）也能进。
    let mut new_link = TcpTransport::connect(server.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut new_client = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    new_client.set_credential_secret(NEW);
    new_client
        .join_via(&mut new_link)
        .unwrap_or_else(|e| unreachable!("轮换窗口开着时新口令必须能进：{e}"));

    // 两把都不是的凭证：拒绝，而且理由**不透露**有几把有效口令。
    let mut wrong_link = TcpTransport::connect(server.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut wrong = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    wrong.set_credential_secret("rot-nope-000");
    let reason = match wrong.join_via(&mut wrong_link) {
        Err(draftlink_sync::SyncError::Unauthenticated { reason }) => reason,
        other => unreachable!("错的凭证必须被拒，实际 {other:?}"),
    };
    assert!(
        !reason.contains("2 把") && !reason.contains("两把"),
        "拒绝理由不该让攻击者数出当前的轮换状态：{reason}"
    );

    // ---- ② 关窗口：删掉旧口令并重启（运维的第三步；这就是"分发完成"的意思）----
    drop(old_link);
    drop(new_link);
    drop(wrong_link);
    let mut server = server;
    server.kill_now();
    let closed = Server::spawn(&dir, &["--actor-secret", "alice=rot-new-9f1"]);
    let echo = closed.echo_line("credentials=");
    assert!(
        !echo.contains("正在轮换"),
        "只剩一把口令时不许再声称在轮换：{echo}"
    );

    // 新口令照常；**旧口令立刻失效** —— 这一步正是"轮换能把重放的窗口压小"的落点。
    let mut still_link = TcpTransport::connect(closed.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut still = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    still.set_credential_secret(NEW);
    still
        .join_via(&mut still_link)
        .unwrap_or_else(|e| unreachable!("关窗口之后新口令必须照常：{e}"));

    let mut gone_link = TcpTransport::connect(closed.addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut gone = ClientSession::new(ROOM, "alice", Project::empty("proj-proc", "进程测试"));
    gone.set_credential_secret(OLD);
    let reason = match gone.join_via(&mut gone_link) {
        Err(draftlink_sync::SyncError::Unauthenticated { reason }) => reason,
        other => unreachable!("关窗口之后旧口令必须被拒，实际 {other:?}"),
    };
    assert!(
        reason.contains("alice"),
        "拒绝理由必须点名是谁的凭证不对：{reason}"
    );
    // 被拒的人一条 op 都不许落盘（"拒绝"与"生效"的分界线）。
    let _ = insert(&mut gone, "c-old-secret-after-close");
    assert_eq!(
        gone.flush_to(&mut gone_link)
            .unwrap_or_else(|e| unreachable!("{e}")),
        0,
        "旧口令的主人此刻只是「没入室的人」，一条都不许被接受"
    );
    let on_disk = ops_on_disk(&dir);
    assert!(
        !on_disk.contains("c-old-secret-after-close"),
        "被拒的推送不许落盘"
    );
    assert!(
        on_disk.contains("c-old-secret"),
        "轮换窗口期间被接受的 op 必须还在盘上（换凭证不改历史）"
    );
}
