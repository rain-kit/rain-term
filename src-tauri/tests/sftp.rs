mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rain_term::core::rdp::cert::CertStore;
use rain_term::core::ssh::archive::Format;
use rain_term::core::ssh::known_hosts::HostKeyStore;
use rain_term::core::ssh::shell::PtySize;
use rain_term::error;
use rain_term::events::NoopSink;
use rain_term::model::{ConnParams, Connection, SaveConnReq, SshParams};
use rain_term::secrets::{MemoryBackend, Secrets};
use rain_term::service::conn::ConnService;
use rain_term::service::hostkey::HostKeyService;
use rain_term::service::pool::ClientPool;
use rain_term::service::session::{SessionEvent, SessionService};
use rain_term::service::sftp::{
    AutoSizeEnd, Direction, FileKind, OpenOptions, PREVIEW_LIMIT, SaveRetry, SftpEvent,
    SftpService, Transfer,
};
use rain_term::store::ConnStore;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use common::sftp_fs::{HOME, SetSize, faults};
use common::{PASSWORD, TestServer, USER, assert_same_tree, pattern, temp_dir, write};

const WAIT: Duration = Duration::from_secs(20);

struct Fixture {
    sftp: Arc<SftpService>,
    sessions: Arc<SessionService>,
    pool: Arc<ClientPool>,
    conns: Arc<ConnService>,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.sessions.close_all();
        self.sftp.close_all();
        self.pool.close_all();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture(srv: &TestServer) -> Fixture {
    let dir = temp_dir();
    let known = dir.join("known_hosts");
    HostKeyStore::new(known.clone(), vec![])
        .add("127.0.0.1", srv.addr.port(), srv.key.public_key())
        .unwrap();
    let host_keys = HostKeyService::new(
        HostKeyStore::new(known, vec![]),
        CertStore::new(dir.join("rdp_known_hosts")),
        Arc::new(NoopSink),
    );
    let conns = Arc::new(ConnService::new(
        ConnStore::new(dir.join("connections.json")),
        Secrets::new(Box::new(MemoryBackend::default())),
        host_keys,
        Arc::new(NoopSink),
    ));
    let pool = ClientPool::new(conns.clone());
    Fixture {
        sftp: SftpService::new(conns.clone(), pool.clone()),
        sessions: SessionService::new(conns.clone(), pool.clone()),
        pool,
        conns,
        dir,
    }
}

impl Fixture {
    fn add_conn(&self, srv: &TestServer, init_dir: &str) -> String {
        let params = SshParams {
            host: "127.0.0.1".into(),
            port: srv.addr.port() as i32,
            user: USER.into(),
            password: PASSWORD.into(),
            keepalive_seconds: 30,
            init_dir: init_dir.into(),
            ..Default::default()
        };
        let conn = Connection {
            name: "srv".into(),
            params: ConnParams::Ssh(params),
            ..Default::default()
        };
        self.conns
            .save(SaveConnReq {
                conn,
                ..Default::default()
            })
            .unwrap()
            .conn
            .id
    }

    async fn open(&self, conn_id: &str) -> Panel {
        let (tx, rx) = unbounded_channel();
        let o = self
            .sftp
            .open(
                conn_id,
                OpenOptions::default(),
                false,
                Box::new(move |e| drop(tx.send(e))),
            )
            .await
            .unwrap();
        Panel {
            id: o.id,
            home: o.path,
            rx,
        }
    }

    /// 本地临时目录下的路径。
    fn local(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

struct Panel {
    id: String,
    home: String,
    rx: UnboundedReceiver<SftpEvent>,
}

fn original(base: &str) -> SaveRetry {
    SaveRetry {
        base: base.into(),
        tried: vec![],
    }
}

/// 一个任务从开始到结束收到的事件。
#[derive(Debug)]
struct Run {
    total: Option<u64>,
    progress: Vec<(u64, u64)>,
    end: SftpEvent,
}

impl Panel {
    async fn next(&mut self) -> SftpEvent {
        tokio::time::timeout(WAIT, self.rx.recv())
            .await
            .expect("等待 SFTP 事件超时")
            .expect("事件通道已关闭")
    }

    /// 收集任务 id 的事件直到它结束；其他任务的事件忽略。
    async fn finish(&mut self, id: &str) -> Run {
        let mut run = Run {
            total: None,
            progress: vec![],
            end: SftpEvent::Done { id: String::new() },
        };
        loop {
            match self.next().await {
                SftpEvent::Started { id: i, total } if i == id => run.total = Some(total),
                SftpEvent::Progress { id: i, done, total } if i == id => {
                    run.progress.push((done, total))
                }
                ev @ (SftpEvent::Done { .. }
                | SftpEvent::Failed { .. }
                | SftpEvent::Cancelled { .. })
                    if event_id(&ev) == id =>
                {
                    run.end = ev;
                    return run;
                }
                SftpEvent::Closed { error } => panic!("等待任务结束时连接断开: {}", error.text()),
                _ => {}
            }
        }
    }

    async fn wait_progress(&mut self, id: &str) -> u64 {
        loop {
            match self.next().await {
                SftpEvent::Progress { id: i, done, .. } if i == id => return done,
                ev @ (SftpEvent::Done { .. }
                | SftpEvent::Failed { .. }
                | SftpEvent::Cancelled { .. })
                    if event_id(&ev) == id =>
                {
                    panic!("任务提前结束: {ev:?}")
                }
                _ => {}
            }
        }
    }
}

fn event_id(ev: &SftpEvent) -> &str {
    match ev {
        SftpEvent::Destination { id, .. }
        | SftpEvent::Started { id, .. }
        | SftpEvent::Progress { id, .. }
        | SftpEvent::Done { id }
        | SftpEvent::Failed { id, .. }
        | SftpEvent::Cancelled { id } => id,
        SftpEvent::Closed { .. } => "",
    }
}

fn single(list: Vec<Transfer>) -> Transfer {
    assert_eq!(list.len(), 1);
    list.into_iter().next().unwrap()
}

#[tokio::test]
async fn browse_and_manage_files() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    write(&srv.remote_file(&format!("{HOME}/b.txt")), b"hello");
    write(&srv.remote_file(&format!("{HOME}/A.log")), b"x");
    write(
        &srv.remote_file(&format!("{HOME}/zdir/inner/deep.txt")),
        b"deep",
    );
    let p = f.open(&id).await;
    assert_eq!(p.home, HOME);

    let l = f.sftp.list(&p.id, ".").await.unwrap();
    assert_eq!(l.path, HOME);
    let names: Vec<_> = l.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        ["zdir", "A.log", "b.txt"],
        "目录在前，名称不区分大小写排序"
    );
    let b = &l.entries[2];
    assert_eq!(
        (b.kind, b.size, b.path.as_str()),
        (FileKind::File, 5, "/home/tester/b.txt")
    );
    assert!(b.mtime.is_some());
    assert_eq!(
        f.sftp.list(&p.id, "zdir/inner/../..").await.unwrap().path,
        HOME
    );
    assert_eq!(
        f.sftp.list(&p.id, "/").await.unwrap().entries[0].name,
        "home"
    );

    let err = f.sftp.list(&p.id, "/nope").await.unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0);
    assert!(
        err.msg.text().contains("文件或目录不存在"),
        "{}",
        err.msg.text()
    );

    f.sftp.mkdir(&p.id, "/home/tester/new").await.unwrap();
    assert!(srv.remote_file("/home/tester/new").is_dir());
    let err = f.sftp.mkdir(&p.id, "/home/tester/new").await.unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0);

    f.sftp
        .rename(&p.id, "/home/tester/b.txt", "/home/tester/new/c.txt")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(srv.remote_file("/home/tester/new/c.txt")).unwrap(),
        b"hello"
    );
    assert!(!srv.remote_file("/home/tester/b.txt").exists());

    f.sftp
        .remove(
            &p.id,
            &["/home/tester/zdir".into(), "/home/tester/A.log".into()],
        )
        .await
        .unwrap();
    let names: Vec<_> = f
        .sftp
        .list(&p.id, HOME)
        .await
        .unwrap()
        .entries
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["new"]);

    f.sftp.close(&p.id);
    let err = f.sftp.list(&p.id, HOME).await.unwrap_err();
    assert_eq!(err.code, error::SFTP_NOT_FOUND.0);
}

#[tokio::test]
async fn preview_text_files() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    write(
        &srv.remote_file(&format!("{HOME}/a.yaml")),
        "name: 中文\n".as_bytes(),
    );
    write(&srv.remote_file(&format!("{HOME}/bin")), b"\x7fELF\0\0");
    let big = vec![b'x'; PREVIEW_LIMIT + 10];
    write(&srv.remote_file(&format!("{HOME}/big.log")), &big);
    std::fs::create_dir_all(srv.remote_file(&format!("{HOME}/dir"))).unwrap();
    let p = f.open(&id).await;

    let v = f.sftp.preview(&p.id, "/home/tester/a.yaml").await.unwrap();
    assert_eq!(
        (v.text.as_str(), v.size, v.truncated),
        ("name: 中文\n", 13, false)
    );

    let v = f.sftp.preview(&p.id, "/home/tester/big.log").await.unwrap();
    assert_eq!(
        (v.text.len(), v.size, v.truncated),
        (PREVIEW_LIMIT, big.len() as u64, true)
    );

    for (path, want) in [
        ("/home/tester/bin", "不是文本文件"),
        ("/home/tester/dir", "不是普通文件"),
        ("/home/tester/nope", "文件或目录不存在"),
    ] {
        let err = f.sftp.preview(&p.id, path).await.unwrap_err();
        assert_eq!(err.code, error::SFTP_FAILED.0);
        assert!(err.msg.text().contains(want), "{path}: {}", err.msg.text());
    }
}

#[tokio::test]
async fn save_edited_text() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let file = srv.remote_file(&format!("{HOME}/app.conf"));
    write(&file, b"port=80\n");
    let p = f.open(&id).await;
    let path = "/home/tester/app.conf";

    let v = f.sftp.preview(&p.id, path).await.unwrap();
    assert!(v.mtime.is_some());
    let saved = f
        .sftp
        .save(
            &p.id,
            path,
            "port=8080\n",
            v.size,
            v.mtime,
            &original(&v.text),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"port=8080\n");
    assert_eq!(saved.size, 10);
    let again = f.sftp.preview(&p.id, path).await.unwrap();
    assert_eq!((again.size, again.mtime), (saved.size, saved.mtime));
    f.sftp
        .save(
            &p.id,
            path,
            "port=9090\n",
            saved.size,
            saved.mtime,
            &original("port=8080\n"),
        )
        .await
        .expect("用保存返回的大小和时间可以继续保存");

    // 打开之后远程被改过：大小或修改时间不一致都拒绝，内容不变。
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    write(&file, b"port=1\n");
    let err = f
        .sftp
        .save(&p.id, path, "mine\n", v.size, v.mtime, &original(&v.text))
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FILE_CHANGED.0);
    assert_eq!(std::fs::read(&file).unwrap(), b"port=1\n");
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    let later =
        std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(v.mtime.unwrap() as u64 + 60);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let err = f
        .sftp
        .save(&p.id, path, "mine\n", v.size, v.mtime, &original(&v.text))
        .await
        .unwrap_err();
    assert_eq!(
        err.code,
        error::SFTP_FILE_CHANGED.0,
        "大小相同但修改时间变了"
    );
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    f.sftp
        .save(&p.id, path, "mine\n", v.size, v.mtime, &original(&v.text))
        .await
        .expect("重新读取后可以再改");
    assert_eq!(std::fs::read(&file).unwrap(), b"mine\n");

    // 超过 1 MB 的文件不能改，远程内容不变。
    let big = vec![b'x'; PREVIEW_LIMIT + 10];
    let big_file = srv.remote_file(&format!("{HOME}/big.log"));
    write(&big_file, &big);
    let v = f.sftp.preview(&p.id, "/home/tester/big.log").await.unwrap();
    assert!(v.truncated);
    let err = f
        .sftp
        .save(
            &p.id,
            "/home/tester/big.log",
            "x",
            v.size,
            v.mtime,
            &original(&v.text),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0);
    assert!(err.msg.text().contains("文件太大"), "{}", err.msg.text());
    assert_eq!(std::fs::read(&big_file).unwrap(), big);

    // 二进制文件不能改。
    let bin = srv.remote_file(&format!("{HOME}/bin"));
    write(&bin, b"\x7fELF\0\0");
    let mtime = f
        .sftp
        .list(&p.id, HOME)
        .await
        .unwrap()
        .entries
        .into_iter()
        .find(|e| e.name == "bin")
        .unwrap()
        .mtime;
    let err = f
        .sftp
        .save(&p.id, "/home/tester/bin", "x", 6, mtime, &original(""))
        .await
        .unwrap_err();
    assert!(
        err.msg.text().contains("不是文本文件"),
        "{}",
        err.msg.text()
    );
    assert_eq!(std::fs::read(&bin).unwrap(), b"\x7fELF\0\0");

    let err = f
        .sftp
        .save(&p.id, "/home/tester/nope", "x", 0, None, &original(""))
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0);
    assert!(
        err.msg.text().contains("文件或目录不存在"),
        "{}",
        err.msg.text()
    );
}

/// 前端编辑框把 \r\n 收成 \n，保存时按打开时的换行还原；这里模拟前端还原后的内容。
#[tokio::test]
async fn save_keeps_crlf() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let file = srv.remote_file(&format!("{HOME}/win.ini"));
    write(&file, b"[a]\r\nx=1\r\n");
    let p = f.open(&id).await;
    let path = "/home/tester/win.ini";
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    assert_eq!(v.text, "[a]\r\nx=1\r\n");
    let edited = v.text.replace("\r\n", "\n").replace("x=1", "x=2\ny=3");
    let out = edited.replace('\n', "\r\n");
    f.sftp
        .save(&p.id, path, &out, v.size, v.mtime, &original(&v.text))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"[a]\r\nx=2\r\ny=3\r\n");
}

#[tokio::test]
async fn reconnect_checks_target_and_original_even_without_mtime() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let path = "/home/tester/app.ini";
    let file = srv.remote_file(path);
    let base = "\u{feff}port=80\r\n";
    let edited = "\u{feff}port=81\r\n";
    for no_mtime in [false, true] {
        faults(&srv.sftp_root)
            .no_mtime
            .store(no_mtime, Ordering::SeqCst);
        write(&file, base.as_bytes());
        let modified = file.metadata().unwrap().modified().unwrap();
        let p = f
            .sftp
            .open(&id, OpenOptions::default(), false, Box::new(|_| {}))
            .await
            .unwrap();
        let v = f.sftp.preview(&p.id, path).await.unwrap();
        assert_eq!(v.mtime.is_none(), no_mtime);
        assert!(v.bom);
        f.sftp.close(&p.id);
        let opts = OpenOptions {
            expected_target: Some(p.target),
            ..Default::default()
        };
        let err = f
            .sftp
            .open(
                &id,
                OpenOptions {
                    sudo: Some(true),
                    ..opts.clone()
                },
                false,
                Box::new(|_| {}),
            )
            .await
            .unwrap_err();
        assert_eq!(err.msg.i18n, "err.sftp.targetChanged");
        let q = f
            .sftp
            .open(&id, opts, false, Box::new(|_| {}))
            .await
            .unwrap();
        write(&file, edited.as_bytes());
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let current = f.sftp.preview(&q.id, path).await.unwrap();
        assert_eq!((v.size, v.mtime), (current.size, current.mtime));
        let err = f
            .sftp
            .save(
                &q.id,
                path,
                "\u{feff}port=82\r\n",
                v.size,
                v.mtime,
                &original(base),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, error::SFTP_FILE_CHANGED.0);
        assert_eq!(std::fs::read(&file).unwrap(), edited.as_bytes());
        f.sftp.close(&q.id);
    }
}

/// 不是 UTF-8 的文件存回去会把认不出的字节换成替换字符，只能看不能改。
#[tokio::test]
async fn save_refuses_non_utf8() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let file = srv.remote_file(&format!("{HOME}/gbk.conf"));
    write(&file, b"name=\xd6\xd0\n");
    let p = f.open(&id).await;
    let path = "/home/tester/gbk.conf";

    let v = f.sftp.preview(&p.id, path).await.unwrap();
    assert!(v.lossy && !v.bom && !v.truncated);
    let err = f
        .sftp
        .save(&p.id, path, &v.text, v.size, v.mtime, &original(&v.text))
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0);
    assert!(err.msg.text().contains("不是 UTF-8"), "{}", err.msg.text());
    assert_eq!(std::fs::read(&file).unwrap(), b"name=\xd6\xd0\n");

    // 超过 1 MB 的文件末尾被截断的半个字符不算。
    let mut big = vec![b'x'; PREVIEW_LIMIT - 1];
    big.extend_from_slice("中文".as_bytes());
    write(&srv.remote_file(&format!("{HOME}/big.txt")), &big);
    let v = f.sftp.preview(&p.id, "/home/tester/big.txt").await.unwrap();
    assert!(v.truncated && !v.lossy);
}

/// BOM 不出现在 text 里，由前端保存时加回去。
#[tokio::test]
async fn preview_reports_bom() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let file = srv.remote_file(&format!("{HOME}/bom.txt"));
    write(&file, "\u{feff}a=1\n".as_bytes());
    let p = f.open(&id).await;
    let path = "/home/tester/bom.txt";
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    assert_eq!((v.text.as_str(), v.bom, v.lossy), ("a=1\n", true, false));
    f.sftp
        .save(
            &p.id,
            path,
            "\u{feff}a=2\n",
            v.size,
            v.mtime,
            &original("\u{feff}a=1\n"),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), "\u{feff}a=2\n".as_bytes());
}

/// 服务器不能修改文件大小时，内容变短也要保存正确。
#[tokio::test]
async fn save_shorter_text() {
    for mode in [SetSize::Works, SetSize::Fails, SetSize::Ignored] {
        let srv = TestServer::start().await;
        *faults(&srv.sftp_root).set_size.lock().unwrap() = mode;
        let f = fixture(&srv);
        let id = f.add_conn(&srv, "");
        let file = srv.remote_file(&format!("{HOME}/a.conf"));
        write(&file, b"a long first line\nsecond\n");
        let p = f.open(&id).await;
        let path = "/home/tester/a.conf";
        let v = f.sftp.preview(&p.id, path).await.unwrap();
        let saved = f
            .sftp
            .save(&p.id, path, "short\n", v.size, v.mtime, &original(&v.text))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"short\n", "{mode:?}");
        assert_eq!(saved.size, 6);
        f.sftp
            .save(
                &p.id,
                path,
                "",
                saved.size,
                saved.mtime,
                &original("short\n"),
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"", "{mode:?}");
    }
}

/// 保存写到一半失败：恢复原来的内容，恢复不了时留下的半截内容不影响再次保存；别人改过的仍然拒绝。
#[tokio::test]
async fn interrupted_save_can_be_retried() {
    let srv = TestServer::start().await;
    let faults = faults(&srv.sftp_root);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let file = srv.remote_file(&format!("{HOME}/a.txt"));
    let old = "o".repeat(200_000);
    write(&file, old.as_bytes());
    let p = f.open(&id).await;
    let path = "/home/tester/a.txt";
    let v = f.sftp.preview(&p.id, path).await.unwrap();

    // 新内容分两个写请求，第二个失败。
    let text = "n".repeat(100_000);
    *faults.fail_writes.lock().unwrap() = vec![false, true];
    let err = f
        .sftp
        .save(&p.id, path, &text, v.size, v.mtime, &original(&v.text))
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_SAVE_INTERRUPTED.0);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        old.as_bytes(),
        "连接还在时恢复原来的内容"
    );

    // 恢复也失败，留下写了一半的内容。
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    *faults.fail_writes.lock().unwrap() = vec![false, true, true, true, true, true];
    f.sftp
        .save(&p.id, path, &text, v.size, v.mtime, &original(&v.text))
        .await
        .unwrap_err();
    // 服务器按顺序处理请求，等前面发出的写请求都处理完。
    f.sftp.preview(&p.id, path).await.unwrap();
    let half = std::fs::read(&file).unwrap();
    assert!(half.len() == old.len() && half[0] == b'n' && half[199_999] == b'o');
    faults.fail_writes.lock().unwrap().clear();

    let retry = SaveRetry {
        base: old.clone(),
        tried: vec![text.clone()],
    };
    // 这时别人又改了文件：拒绝，内容不变。
    let mut other = half.clone();
    other.extend_from_slice(b"appended\n");
    write(&file, &other);
    let err = f
        .sftp
        .save(&p.id, path, &text, v.size, v.mtime, &retry)
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FILE_CHANGED.0);
    assert_eq!(std::fs::read(&file).unwrap(), other);

    // 只有自己写了一半的内容：重新连接后也能接着保存，草稿可以又改过。
    write(&file, &half);
    let q = f.open(&id).await;
    let draft = "m".repeat(150_000);
    let saved = f
        .sftp
        .save(&q.id, path, &draft, v.size, v.mtime, &retry)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), draft.as_bytes());
    f.sftp
        .save(
            &q.id,
            path,
            "done\n",
            saved.size,
            saved.mtime,
            &original(&draft),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"done\n");
}

#[tokio::test]
async fn save_denied_keeps_content() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let file = srv.remote_file(&format!("{HOME}/ro.conf"));
    write(&file, b"keep\n");
    let p = f.open(&id).await;
    let path = "/home/tester/ro.conf";
    let v = f.sftp.preview(&p.id, path).await.unwrap();
    *faults(&srv.sftp_root).deny_open.lock().unwrap() = Some("ro.conf".into());
    let err = f
        .sftp
        .save(&p.id, path, "x\n", v.size, v.mtime, &original(&v.text))
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0, "没有开始写，不算保存中断");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep\n");
}

#[tokio::test]
async fn dir_size_sums_tree() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    write(&srv.remote_file(&format!("{HOME}/proj/a.bin")), &[0; 1000]);
    write(&srv.remote_file(&format!("{HOME}/proj/empty")), b"");
    for i in 0..40 {
        write(
            &srv.remote_file(&format!("{HOME}/proj/d{i}/sub/f.txt")),
            &[1; 10],
        );
    }
    let p = f.open(&id).await;

    let s = f
        .sftp
        .dir_size(&p.id, "/home/tester/proj")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (s.bytes, s.files, s.partial),
        (1000 + 40 * 10, Some(42), false)
    );

    let err = f
        .sftp
        .dir_size(&p.id, "/home/tester/nope")
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_FAILED.0);
    assert!(
        err.msg.text().contains("文件或目录不存在"),
        "{}",
        err.msg.text()
    );

    srv.sftp_delay_ms.store(50, Ordering::SeqCst);
    let sizing = tokio::spawn({
        let (sftp, pid) = (f.sftp.clone(), p.id.clone());
        async move { sftp.dir_size(&pid, "/home/tester/proj").await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    f.sftp.cancel_dir_size(&p.id).unwrap();
    let r = tokio::time::timeout(WAIT, sizing).await.unwrap().unwrap();
    assert_eq!(r.unwrap(), None, "取消后返回 None");

    srv.sftp_delay_ms.store(0, Ordering::SeqCst);
    let s = f.sftp.dir_size(&p.id, "/home/tester/proj").await.unwrap();
    assert!(s.is_some(), "取消之后还能再算");
}

#[tokio::test]
async fn auto_sizes_unsupported_without_du() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    std::fs::create_dir_all(srv.remote_file(&format!("{HOME}/sub"))).unwrap();
    let p = f.open(&id).await;
    assert!(
        !f.sftp.du_supported(&p.id).await.unwrap(),
        "测试服务器不能执行命令"
    );
    let end = f
        .sftp
        .auto_sizes(&p.id, HOME, |d| panic!("不应有结果: {d:?}"))
        .await
        .unwrap();
    assert_eq!(end, AutoSizeEnd::Unsupported);
    let s = f.sftp.dir_size(&p.id, "/home/tester/sub").await.unwrap();
    assert_eq!(s.map(|s| s.bytes), Some(0), "不支持 du 时仍可手动计算");
}

#[tokio::test]
async fn archive_unavailable_without_exec() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    std::fs::create_dir_all(srv.remote_file(&format!("{HOME}/sub"))).unwrap();
    std::fs::write(srv.remote_file(&format!("{HOME}/a.tar.gz")), b"x").unwrap();
    let p = f.open(&id).await;
    let tools = f.sftp.archive_tools(&p.id, true).await.unwrap();
    assert!(
        tools.compress.is_empty() && tools.extract.is_empty(),
        "测试服务器不能执行命令"
    );

    let e = f
        .sftp
        .compress(&p.id, &[format!("{HOME}/sub")], HOME, "sub", Format::TarGz)
        .await
        .unwrap_err();
    assert_eq!(e.msg.i18n, "err.archive.unsupported");
    let e = f
        .sftp
        .compress(
            &p.id,
            &[format!("{HOME}/sub")],
            "relative",
            "sub",
            Format::TarGz,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, error::PARAM_INVALID.0, "保存位置要是绝对路径");
    let e = f
        .sftp
        .extract(&p.id, &format!("{HOME}/a.tar.gz"), HOME)
        .await
        .unwrap_err();
    assert_eq!(e.msg.i18n, "err.archive.unsupported");
    let e = f
        .sftp
        .extract(&p.id, &format!("{HOME}/sub"), HOME)
        .await
        .unwrap_err();
    assert_eq!(e.msg.i18n, "err.sftp.onPath", "不是压缩包");
}

#[tokio::test]
async fn start_dir_follows_init_dir() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    std::fs::create_dir_all(srv.remote_file("/home/tester/sub")).unwrap();
    std::fs::create_dir_all(srv.remote_file("/srv/app")).unwrap();
    write(&srv.remote_file("/srv/file"), b"");
    for (init, want) in [
        ("~/sub", "/home/tester/sub"),
        ("/srv/app/", "/srv/app"),
        ("/srv/file", HOME),
        ("/missing", HOME),
        ("~", HOME),
    ] {
        let id = f.add_conn(&srv, init);
        let p = f.open(&id).await;
        assert_eq!(p.home, want, "init_dir = {init}");
        f.sftp.close(&p.id);
    }
}

#[tokio::test]
async fn upload_and_download_trees() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;

    let src = f.local("up/proj");
    write(&src.join("big.bin"), &pattern(3 * 1024 * 1024 + 17, 1));
    write(&src.join("empty"), b"");
    write(&src.join("sub/a.txt"), b"aaa");
    std::fs::create_dir_all(src.join("sub/emptydir")).unwrap();
    let single_file = f.local("up/one.bin");
    write(&single_file, &pattern(100_000, 2));
    write(&srv.remote_file("/home/tester/one.bin"), b"old content");

    let paths = vec![src.display().to_string(), single_file.display().to_string()];
    let list = f.sftp.upload_confirmed(&p.id, &paths, HOME, &[1]).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(
        (
            list[0].direction,
            list[0].name.as_str(),
            list[0].dst.as_str()
        ),
        (Direction::Upload, "proj", "/home/tester/proj")
    );
    let run = p.finish(&list[0].id).await;
    assert_eq!(
        run.end,
        SftpEvent::Done {
            id: list[0].id.clone()
        }
    );
    let total = 3 * 1024 * 1024 + 17 + 3;
    assert_eq!(run.total, Some(total));
    assert!(
        run.progress.windows(2).all(|w| w[0].0 <= w[1].0),
        "进度单调递增: {:?}",
        run.progress
    );
    assert!(run.progress.iter().all(|&(d, t)| d <= t && t == total));
    let run = p.finish(&list[1].id).await;
    assert_eq!(
        run.end,
        SftpEvent::Done {
            id: list[1].id.clone()
        }
    );
    assert_same_tree(&src, &srv.remote_file("/home/tester/proj"));
    assert_eq!(
        std::fs::read(srv.remote_file("/home/tester/one.bin")).unwrap(),
        pattern(100_000, 2),
        "同名文件被覆盖"
    );

    let dl = f.local("down");
    std::fs::create_dir_all(&dl).unwrap();
    let dl_dir = dl.display().to_string();
    let t = single(
        f.sftp
            .download(&p.id, &["/home/tester/proj".into()], &dl_dir)
            .unwrap(),
    );
    assert_eq!(
        (t.direction, t.dst.clone()),
        (Direction::Download, dl.join("proj").display().to_string())
    );
    let run = p.finish(&t.id).await;
    assert_eq!(
        (run.total, run.end),
        (Some(total), SftpEvent::Done { id: t.id.clone() })
    );
    assert_same_tree(&src, &dl.join("proj"));

    let t = single(
        f.sftp
            .download(&p.id, &["/home/tester/one.bin".into()], &dl_dir)
            .unwrap(),
    );
    assert_eq!(
        p.finish(&t.id).await.end,
        SftpEvent::Done { id: t.id.clone() }
    );
    assert_eq!(
        std::fs::read(dl.join("one.bin")).unwrap(),
        pattern(100_000, 2)
    );

    let t = single(
        f.sftp
            .download(&p.id, &["/home/tester/missing".into()], &dl_dir)
            .unwrap(),
    );
    match p.finish(&t.id).await.end {
        SftpEvent::Failed { error, .. } => assert!(
            error.text().contains("文件或目录不存在"),
            "{}",
            error.text()
        ),
        other => panic!("{other:?}"),
    }
    let t = single(
        f.sftp
            .upload(&p.id, &[f.local("missing").display().to_string()], HOME)
            .unwrap(),
    );
    match p.finish(&t.id).await.end {
        SftpEvent::Failed { error, .. } => assert_eq!(error.i18n, "err.sftp.onPath"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn upload_authorization_is_per_source_and_rechecked_in_queue() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let paths = ["a/file", "b/file", "c/file", "d/other"].map(|s| f.local(s).display().to_string());
    for (src, contents) in paths.iter().zip(["first", "second", "third", "fourth"]) {
        write(Path::new(src), contents.as_bytes());
    }
    assert!(f.sftp.upload(&p.id, &paths, "").is_err());
    let same = f.sftp.upload(&p.id, &paths[..2], HOME).unwrap();
    let next = f.sftp.upload(&p.id, &paths[2..], HOME).unwrap();
    write(&srv.remote_file(&format!("{HOME}/other")), b"external");
    assert!(matches!(
        p.finish(&same[0].id).await.end,
        SftpEvent::Done { .. }
    ));
    for t in [&same[1], &next[0], &next[1]] {
        assert!(matches!(
            p.finish(&t.id).await.end,
            SftpEvent::Failed { .. }
        ));
    }
    let dest = srv.remote_file(&format!("{HOME}/file"));
    assert_eq!(std::fs::read(&dest).unwrap(), b"first");
    let retry = f
        .sftp
        .upload_confirmed(&p.id, &paths[2..], HOME, &[0])
        .unwrap();
    assert!(matches!(
        p.finish(&retry[0].id).await.end,
        SftpEvent::Done { .. }
    ));
    assert!(matches!(
        p.finish(&retry[1].id).await.end,
        SftpEvent::Failed { .. }
    ));
    assert_eq!(std::fs::read(&dest).unwrap(), b"third");
    assert_eq!(
        std::fs::read(srv.remote_file(&format!("{HOME}/other"))).unwrap(),
        b"external"
    );
}

#[tokio::test]
async fn upload_does_not_truncate_or_remove_an_occupied_temp_name() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("test.txt");
    write(&src, b"new");
    faults(&srv.sftp_root)
        .collide_temp
        .store(true, Ordering::SeqCst);
    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    assert!(matches!(
        p.finish(&t.id).await.end,
        SftpEvent::Failed { .. }
    ));
    let mut files = srv.remote_file(HOME).read_dir().unwrap();
    let occupied = files.next().unwrap().unwrap().path();
    assert_eq!(std::fs::read(occupied).unwrap(), b"someone else");
    assert!(files.next().is_none());
}

#[tokio::test]
async fn transfer_does_not_replace_late_arrivals() {
    let srv = TestServer::start().await;
    srv.sftp_delay_ms.store(5, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("up/big.bin");
    let remote = format!("{HOME}/big.bin");
    let dst = srv.remote_file(&remote);
    let dl = f.local("down");
    let data = pattern(8 * 1024 * 1024, 6);
    write(&src, &data);
    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    p.wait_progress(&t.id).await;
    write(&dst, b"external");
    assert!(matches!(
        p.finish(&t.id).await.end,
        SftpEvent::Failed { .. }
    ));
    assert_eq!(std::fs::read(&dst).unwrap(), b"external");
    assert_eq!(srv.remote_file(HOME).read_dir().unwrap().count(), 1);
    write(&dst, &data);
    std::fs::create_dir(&dl).unwrap();
    let t = single(
        f.sftp
            .download(&p.id, &[remote], &dl.display().to_string())
            .unwrap(),
    );
    p.wait_progress(&t.id).await;
    write(&dl.join("big.bin"), b"external");
    assert!(matches!(p.finish(&t.id).await.end, SftpEvent::Done { .. }));
    assert_eq!(std::fs::read(dl.join("big.bin")).unwrap(), b"external");
    assert_eq!(std::fs::read(dl.join("big (1).bin")).unwrap(), data);
    assert_eq!(dl.read_dir().unwrap().count(), 2);
}

#[tokio::test]
async fn overwrite_failures_leave_original_and_no_temp() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let faults = faults(&srv.sftp_root);
    let src = f.local("test.txt");
    let dst = srv.remote_file(&format!("{HOME}/test.txt"));
    write(&src, b"new");
    write(&dst, b"original");
    for no_replace in [false, true] {
        faults.no_replace.store(no_replace, Ordering::SeqCst);
        *faults.fail_writes.lock().unwrap() = vec![!no_replace];
        let mut p = f.open(&id).await;
        let t = single(
            f.sftp
                .upload_confirmed(&p.id, &[src.display().to_string()], HOME, &[0])
                .unwrap(),
        );
        assert!(matches!(
            p.finish(&t.id).await.end,
            SftpEvent::Failed { .. }
        ));
        assert_eq!(std::fs::read(&dst).unwrap(), b"original");
        assert_eq!(srv.remote_file(HOME).read_dir().unwrap().count(), 1);
        f.sftp.close(&p.id);
    }
}

#[tokio::test]
async fn download_avoids_existing_and_queued_names() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let dl = f.local("down");
    write(&dl.join("same.txt"), b"original");
    let files = [format!("{HOME}/a/same.txt"), format!("{HOME}/b/same.txt")];
    write(&srv.remote_file(&files[0]), b"one");
    write(&srv.remote_file(&files[1]), b"two");
    let tasks = f
        .sftp
        .download(&p.id, &files, &dl.display().to_string())
        .unwrap();
    for (i, task) in tasks.iter().enumerate() {
        let path = dl.join(format!("same ({}).txt", i + 1));
        assert_eq!(
            p.next().await,
            SftpEvent::Destination {
                id: task.id.clone(),
                dst: path.display().to_string()
            }
        );
        assert!(matches!(
            p.finish(&task.id).await.end,
            SftpEvent::Done { .. }
        ));
        assert_eq!(std::fs::read(path).unwrap(), [b"one", b"two"][i].as_slice());
    }
    assert_eq!(std::fs::read(dl.join("same.txt")).unwrap(), b"original");
    assert_eq!(dl.read_dir().unwrap().count(), 3);
}

#[tokio::test]
async fn download_replaces_only_the_confirmed_version() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let dl = f.local("down");
    let dir = dl.display().to_string();
    let remote = format!("{HOME}/file.txt");
    let dst = dl.join("file.txt");
    write(&srv.remote_file(&remote), b"new");
    write(&dst, b"original");
    for changed in [false, true] {
        let conflict = f
            .sftp
            .download_conflict(&p.id, &remote, &dir)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(conflict.path(), dst);
        if changed {
            write(&dst, b"changed after confirmation");
        }
        let task = f.sftp.download_replacing(conflict).unwrap();
        assert!(matches!(
            p.finish(&task.id).await.end,
            SftpEvent::Done { .. }
        ));
        if changed {
            assert_eq!(std::fs::read(&dst).unwrap(), b"changed after confirmation");
            assert_eq!(std::fs::read(dl.join("file (1).txt")).unwrap(), b"new");
        } else {
            assert_eq!(std::fs::read(&dst).unwrap(), b"new");
            assert_eq!(dl.read_dir().unwrap().count(), 1);
        }
    }
    assert_eq!(dl.read_dir().unwrap().count(), 2);
}

#[tokio::test]
async fn cancelled_replacements_preserve_both_originals() {
    let srv = TestServer::start().await;
    srv.sftp_delay_ms.store(5, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("up/big.bin");
    let remote = format!("{HOME}/big.bin");
    let dst = srv.remote_file(&remote);
    let dl = f.local("down");
    let data = pattern(16 * 1024 * 1024, 3);
    write(&src, &data);
    write(&dst, b"remote");
    write(&dl.join("big.bin"), b"local");
    let t = single(
        f.sftp
            .upload_confirmed(&p.id, &[src.display().to_string()], HOME, &[0])
            .unwrap(),
    );
    p.wait_progress(&t.id).await;
    assert_eq!(std::fs::read(&dst).unwrap(), b"remote");
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert!(matches!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { .. }
    ));
    assert_eq!(std::fs::read(&dst).unwrap(), b"remote");
    assert_eq!(srv.remote_file(HOME).read_dir().unwrap().count(), 1);
    write(&dst, &data);
    let conflict = f
        .sftp
        .download_conflict(&p.id, &remote, &dl.display().to_string())
        .await
        .unwrap()
        .unwrap();
    let t = f.sftp.download_replacing(conflict).unwrap();
    p.wait_progress(&t.id).await;
    assert_eq!(std::fs::read(dl.join("big.bin")).unwrap(), b"local");
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert!(matches!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { .. }
    ));
    assert_eq!(std::fs::read(dl.join("big.bin")).unwrap(), b"local");
    assert_eq!(dl.read_dir().unwrap().count(), 1);
}

#[tokio::test]
async fn cancel_removes_partial_file() {
    let srv = TestServer::start().await;
    srv.sftp_delay_ms.store(5, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("big.bin");
    write(&src, &pattern(32 * 1024 * 1024, 3));

    let ts = f
        .sftp
        .upload(
            &p.id,
            &[src.display().to_string(), src.display().to_string()],
            "/home/tester/",
        )
        .unwrap();
    f.sftp.cancel(&p.id, &ts[1].id).unwrap();
    p.wait_progress(&ts[0].id).await;
    f.sftp.cancel(&p.id, &ts[0].id).unwrap();
    let run = p.finish(&ts[0].id).await;
    assert_eq!(
        run.end,
        SftpEvent::Cancelled {
            id: ts[0].id.clone()
        }
    );
    assert_eq!(
        p.next().await,
        SftpEvent::Cancelled {
            id: ts[1].id.clone()
        },
        "排队中的任务取消后不会开始"
    );
    assert!(
        !srv.remote_file("/home/tester/big.bin").exists(),
        "取消上传后删除远程的半截文件"
    );

    write(
        &srv.remote_file("/home/tester/big.bin"),
        &pattern(32 * 1024 * 1024, 3),
    );
    let dl = f.local("dl");
    std::fs::create_dir_all(&dl).unwrap();
    let t = single(
        f.sftp
            .download(
                &p.id,
                &["/home/tester/big.bin".into()],
                &dl.display().to_string(),
            )
            .unwrap(),
    );
    p.wait_progress(&t.id).await;
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert_eq!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { id: t.id.clone() }
    );
    assert!(!dl.join("big.bin").exists(), "取消下载后删除本地的半截文件");
    f.sftp.cancel(&p.id, &t.id).unwrap();

    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], "/home/tester/up")
            .unwrap(),
    );
    let ev = p.finish(&t.id).await.end;
    assert!(
        matches!(ev, SftpEvent::Failed { .. }),
        "目标目录不存在: {ev:?}"
    );
}

/// 目录里的几个文件同时在传时取消，两边都不留下写了一半的文件。
#[tokio::test]
async fn cancel_tree_leaves_no_partial_files() {
    let srv = TestServer::start().await;
    srv.sftp_delay_ms.store(5, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;

    let src = f.local("many");
    for i in 0..8 {
        write(&src.join(format!("f{i}.bin")), &pattern(4 * 1024 * 1024, i));
    }
    let complete_or_absent = |dir: &Path| {
        for i in 0..8 {
            let path = dir.join(format!("f{i}.bin"));
            if path.exists() {
                assert_eq!(
                    std::fs::read(&path).unwrap(),
                    pattern(4 * 1024 * 1024, i),
                    "{path:?} 不完整"
                );
            }
        }
    };

    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    p.wait_progress(&t.id).await;
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert_eq!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { id: t.id.clone() }
    );
    complete_or_absent(&srv.remote_file("/home/tester/many"));

    let remote = srv.remote_file("/home/tester/many");
    for i in 0..8 {
        write(
            &remote.join(format!("f{i}.bin")),
            &pattern(4 * 1024 * 1024, i),
        );
    }
    let dl = f.local("dl");
    std::fs::create_dir_all(&dl).unwrap();
    let t = single(
        f.sftp
            .download(
                &p.id,
                &["/home/tester/many".into()],
                &dl.display().to_string(),
            )
            .unwrap(),
    );
    p.wait_progress(&t.id).await;
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert_eq!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { id: t.id.clone() }
    );
    complete_or_absent(&dl.join("many"));
}

/// 取消时打开文件的请求已经发出、还没有回复：服务器随后仍会新建或清空文件，也要删掉。
#[tokio::test]
async fn cancel_removes_files_still_opening() {
    let srv = TestServer::start().await;
    faults(&srv.sftp_root)
        .open_delay_ms
        .store(100, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("many");
    for i in 0..8 {
        write(&src.join(format!("f{i}.txt")), b"new content");
    }

    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    // 开始后先建目录，再发出打开请求；这时第一个还在等。
    let dir = srv.remote_file("/home/tester/many");
    while !dir.exists() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert_eq!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { id: t.id.clone() }
    );
    // 即使服务器晚些才处理，也不能再冒出文件。
    tokio::time::sleep(Duration::from_millis(600)).await;
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(
        faults(&srv.sftp_root).open_files.load(Ordering::SeqCst),
        0,
        "句柄都已关闭"
    );
}

/// 打开失败的文件没有动过，传输中断时不能删。
#[tokio::test]
async fn failed_open_is_not_deleted() {
    let srv = TestServer::start().await;
    *faults(&srv.sftp_root).deny_open.lock().unwrap() = Some("f0.txt".into());
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("many");
    write(&src.join("f0.txt"), b"new");
    write(&srv.remote_file("/home/tester/many/f0.txt"), b"keep");
    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    let ev = p.finish(&t.id).await.end;
    assert!(matches!(ev, SftpEvent::Failed { .. }), "{ev:?}");
    assert_eq!(
        std::fs::read(srv.remote_file("/home/tester/many/f0.txt")).unwrap(),
        b"keep"
    );

    // 下载：本地目标是同名目录，自动改名，目录和里面的内容都还在。
    write(&srv.remote_file("/home/tester/one.txt"), b"x");
    let dl = f.local("dl");
    write(&dl.join("one.txt/inside"), b"keep");
    let t = single(
        f.sftp
            .download(
                &p.id,
                &["/home/tester/one.txt".into()],
                &dl.display().to_string(),
            )
            .unwrap(),
    );
    let ev = p.finish(&t.id).await.end;
    assert!(matches!(ev, SftpEvent::Done { .. }), "{ev:?}");
    assert_eq!(std::fs::read(dl.join("one (1).txt")).unwrap(), b"x");
    assert_eq!(std::fs::read(dl.join("one.txt/inside")).unwrap(), b"keep");
}

/// 在不同时刻取消小文件的下载，本地都不留下不完整的文件。
#[tokio::test]
async fn cancel_download_at_any_moment() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    for i in 0..40 {
        write(
            &srv.remote_file(&format!("/home/tester/many/f{i}.bin")),
            &pattern(10_000, i),
        );
    }
    let mut cancelled = 0;
    for round in 0..30u64 {
        let dl = f.local(&format!("dl{round}"));
        std::fs::create_dir_all(&dl).unwrap();
        let t = single(
            f.sftp
                .download(
                    &p.id,
                    &["/home/tester/many".into()],
                    &dl.display().to_string(),
                )
                .unwrap(),
        );
        while !matches!(p.next().await, SftpEvent::Started { .. }) {}
        tokio::time::sleep(Duration::from_micros(round * 700)).await;
        f.sftp.cancel(&p.id, &t.id).unwrap();
        if matches!(p.finish(&t.id).await.end, SftpEvent::Cancelled { .. }) {
            cancelled += 1;
        }
        // 晚到的新建也要能看到。
        tokio::time::sleep(Duration::from_millis(20)).await;
        for i in 0..40 {
            let path = dl.join("many").join(format!("f{i}.bin"));
            if path.exists() {
                assert_eq!(
                    std::fs::read(&path).unwrap(),
                    pattern(10_000, i),
                    "{path:?} 不完整"
                );
            }
        }
    }
    assert!(cancelled > 0, "至少有几次是传到一半取消的");
}

/// 几个大文件合计的在途数据有上限：下载时一次只传一个大文件，小文件仍然几个一起传。
#[tokio::test]
async fn big_files_share_flight_limit() {
    let srv = TestServer::start().await;
    srv.sftp_delay_ms.store(1, Ordering::SeqCst);
    let faults = faults(&srv.sftp_root);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let (big, small) = (f.local("big"), f.local("small"));
    for i in 0..4 {
        write(&big.join(format!("f{i}.bin")), &pattern(3 * 1024 * 1024, i));
        write(&small.join(format!("f{i}.bin")), &pattern(200_000, i));
    }
    let dl = f.local("dl");
    std::fs::create_dir_all(&dl).unwrap();
    for (dir, up, down) in [(&big, 2, 1), (&small, 4, 4)] {
        let name = dir.file_name().unwrap().to_str().unwrap();
        faults.max_open_files.store(0, Ordering::SeqCst);
        let t = single(
            f.sftp
                .upload(&p.id, &[dir.display().to_string()], HOME)
                .unwrap(),
        );
        assert_eq!(
            p.finish(&t.id).await.end,
            SftpEvent::Done { id: t.id.clone() }
        );
        let n = faults.max_open_files.swap(0, Ordering::SeqCst);
        assert!(n <= up, "上传 {name} 同时打开 {n} 个");
        let t = single(
            f.sftp
                .download(
                    &p.id,
                    &[format!("{HOME}/{name}")],
                    &dl.display().to_string(),
                )
                .unwrap(),
        );
        assert_eq!(
            p.finish(&t.id).await.end,
            SftpEvent::Done { id: t.id.clone() }
        );
        let n = faults.max_open_files.load(Ordering::SeqCst);
        assert!(n <= down, "下载 {name} 同时打开 {n} 个");
        assert!(name == "big" || n > 1, "小文件仍然几个一起传: {n}");
        assert_same_tree(dir, &dl.join(name));
    }
}

/// 服务器不再回复时，取消也要在有限的时间内结束。耗时约一分钟，用 cargo test --test sftp -- --ignored 运行。
#[tokio::test]
#[ignore]
async fn cancel_does_not_hang_on_silent_server() {
    let srv = TestServer::start().await;
    faults(&srv.sftp_root)
        .open_delay_ms
        .store(600_000, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("a.txt");
    write(&src, b"x");
    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    while !matches!(p.next().await, SftpEvent::Started { .. }) {}
    tokio::time::sleep(Duration::from_millis(100)).await;
    f.sftp.cancel(&p.id, &t.id).unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(70), p.rx.recv())
        .await
        .expect("取消一直没有结束");
    assert_eq!(ev, Some(SftpEvent::Cancelled { id: t.id.clone() }));
}

#[tokio::test]
async fn shares_connection_with_terminal() {
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let (tx, mut term_rx) = unbounded_channel();
    let term = f
        .sessions
        .open(
            &id,
            PtySize { cols: 80, rows: 24 },
            false,
            Box::new(move |e| drop(tx.send(e))),
        )
        .await
        .unwrap();
    let p = f.open(&id).await;
    let q = f.open(&id).await;
    assert_eq!(
        (
            srv.accepted.load(Ordering::SeqCst),
            f.pool.count(),
            f.sftp.panel_count()
        ),
        (1, 1, 2)
    );
    f.sftp.list(&q.id, "/").await.unwrap();

    f.sftp.close(&p.id);
    f.sftp.close(&q.id);
    f.sessions.write(&term, b"echo alive\r").await.unwrap();
    let mut out = String::new();
    while !out.contains("alive\r\n") {
        match tokio::time::timeout(WAIT, term_rx.recv()).await.unwrap() {
            Some(SessionEvent::Output(d)) => {
                f.sessions.ack(&term, d.len());
                out.push_str(&String::from_utf8_lossy(&d));
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(f.pool.count(), 1, "关闭 SFTP 面板不影响终端");

    f.sessions.close(&term).await;
    let ok = tokio::time::timeout(WAIT, async {
        while f.pool.count() != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(ok.is_ok(), "终端和面板都关闭后断开 SSH 连接");
}

#[tokio::test]
async fn server_disconnect_closes_panel() {
    let srv = TestServer::start().await;
    srv.sftp_delay_ms.store(5, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("big.bin");
    write(&src, &pattern(32 * 1024 * 1024, 4));
    let t = single(
        f.sftp
            .upload(&p.id, &[src.display().to_string()], HOME)
            .unwrap(),
    );
    p.wait_progress(&t.id).await;

    srv.kick_all().await;
    let closed = loop {
        match p.next().await {
            SftpEvent::Closed { error } => break error,
            SftpEvent::Progress { .. } | SftpEvent::Started { .. } => {}
            other => panic!("断开后只应收到 Closed: {other:?}"),
        }
    };
    assert_eq!(closed.i18n, "err.ssh.serverClosed");
    assert!(
        tokio::time::timeout(WAIT, p.rx.recv())
            .await
            .unwrap()
            .is_none(),
        "Closed 之后不应再有消息"
    );
    assert_eq!(
        f.sftp.list(&p.id, HOME).await.unwrap_err().code,
        error::SFTP_NOT_FOUND.0
    );
    assert_eq!(f.sftp.panel_count(), 0);

    let q = f.open(&id).await;
    assert_eq!(q.home, HOME, "断开后可以重新打开");
    assert_eq!(
        srv.remote_file(HOME).read_dir().unwrap().count(),
        0,
        "重连时清理上次断线留下的临时文件"
    );
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn subsystem_disabled() {
    let srv = TestServer::start().await;
    srv.sftp_off.store(true, Ordering::SeqCst);
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let err = f
        .sftp
        .open(&id, OpenOptions::default(), false, Box::new(|_| {}))
        .await
        .unwrap_err();
    assert_eq!(err.code, error::SFTP_OPEN_FAILED.0);
    assert!(
        err.msg.text().contains("服务器未启用 SFTP"),
        "{}",
        err.msg.text()
    );
    assert_eq!(f.pool.count(), 0, "打开失败后释放连接");
}

/// 1GB 文件上传下载。耗时较长，用 cargo test --release --test sftp -- --ignored --nocapture 运行。
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn transfer_1gb() {
    const SIZE: u64 = 1 << 30;
    let srv = TestServer::start().await;
    let f = fixture(&srv);
    let id = f.add_conn(&srv, "");
    let mut p = f.open(&id).await;
    let src = f.local("1g.bin");
    {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&src).unwrap());
        let chunk = pattern(1 << 20, 5);
        for i in 0..(SIZE >> 20) {
            let mut c = chunk.clone();
            c[..8].copy_from_slice(&i.to_le_bytes());
            w.write_all(&c).unwrap();
        }
    }
    let src_s = src.display().to_string();

    let t = single(
        f.sftp
            .upload(&p.id, std::slice::from_ref(&src_s), HOME)
            .unwrap(),
    );
    loop {
        if p.wait_progress(&t.id).await > SIZE / 3 {
            break;
        }
    }
    f.sftp.cancel(&p.id, &t.id).unwrap();
    assert_eq!(
        p.finish(&t.id).await.end,
        SftpEvent::Cancelled { id: t.id.clone() }
    );
    assert!(!srv.remote_file("/home/tester/1g.bin").exists());

    for direction in [Direction::Upload, Direction::Download] {
        let start = std::time::Instant::now();
        let dl = f.local("dl");
        std::fs::create_dir_all(&dl).unwrap();
        let t = match direction {
            Direction::Upload => single(
                f.sftp
                    .upload(&p.id, std::slice::from_ref(&src_s), HOME)
                    .unwrap(),
            ),
            Direction::Download => single(
                f.sftp
                    .download(
                        &p.id,
                        &["/home/tester/1g.bin".into()],
                        &dl.display().to_string(),
                    )
                    .unwrap(),
            ),
            Direction::Compress | Direction::Extract => unreachable!(),
        };
        let run = p.finish(&t.id).await;
        assert_eq!(run.end, SftpEvent::Done { id: t.id.clone() });
        assert_eq!(run.total, Some(SIZE));
        assert!(run.progress.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(run.progress.iter().all(|&(d, t)| d <= SIZE && t == SIZE));
        let secs = start.elapsed().as_secs_f64();
        println!(
            "{direction:?}: {:.1}s，{:.0} MB/s，进度事件 {} 条",
            secs,
            1024.0 / secs,
            run.progress.len()
        );
    }
    let same = |a: &Path, b: &Path| {
        use std::io::Read;
        let (mut x, mut y) = (
            std::fs::File::open(a).unwrap(),
            std::fs::File::open(b).unwrap(),
        );
        let (mut bx, mut by) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
        loop {
            let n = x.read(&mut bx).unwrap();
            y.read_exact(&mut by[..n]).unwrap();
            if bx[..n] != by[..n] {
                return false;
            }
            if n == 0 {
                return y.read(&mut by).unwrap() == 0;
            }
        }
    };
    assert!(
        same(&src, &srv.remote_file("/home/tester/1g.bin")),
        "上传后内容一致"
    );
    assert!(same(&src, &f.local("dl/1g.bin")), "下载后内容一致");
}
