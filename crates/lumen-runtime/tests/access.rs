//! A program reaches only what the `Access` of its runtime allows, whichever API it goes through.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lumen_os::access::{Access, Caps};
use lumen_os::vfs::{FileSystem, OsFs, Restricted};
use lumen_runtime::{ConsoleOut, Embedding, Runtime, SharedWriter};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .trim_end()
            .to_string()
    }
}

/// A folder with `app/` (what the program may use) next to `secret.*` (what it may not).
struct Tree(PathBuf);

impl Tree {
    fn new() -> Tree {
        let root = OsFs
            .mkdtemp(&std::env::temp_dir().join("lumen-access-").to_string_lossy())
            .unwrap();
        let root = lumen_host_path(Path::new(&root));
        std::fs::create_dir(root.join("app")).unwrap();
        for (name, text) in [
            ("secret.txt", "secret"),
            ("secret.js", "module.exports = 'secret'"),
            ("secret.mjs", "export default 'secret'"),
            ("app/data.txt", "data"),
            ("app/lib.js", "module.exports = 'lib'"),
            ("app/lib.mjs", "export default 'lib'"),
            (
                "app/worker.js",
                "
                const { parentPort } = require('worker_threads');
                const tried = (f) => { try { return f(); } catch (e) { return e.code; } };
                parentPort.postMessage([
                    tried(() => require('fs').readFileSync(__dirname + '/data.txt', 'utf8')),
                    tried(() => require('fs').readFileSync(__dirname + '/../secret.txt', 'utf8')),
                    tried(() => require('child_process').execSync('echo hi').toString()),
                ].join());",
            ),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        Tree(root)
    }

    fn folder(&self) -> Access {
        let app = self.0.join("app");
        let files = Restricted::folder(Arc::new(OsFs), &app.to_string_lossy()).unwrap();
        Access::none().with_files(Arc::new(files))
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lumen_host_path(path: &Path) -> PathBuf {
    PathBuf::from(OsFs.realpath(&path.to_string_lossy()).unwrap())
}

const PRELUDE: &str = "
    const report = (name, value) => console.log(name + ': ' + value);
    const tryIt = async (name, f) => {
        try { report(name, await f()); } catch (e) { report(name, e.code || e.message); }
    };
";

/// Runs `body` (an async function's) as `app/main.js`, and again as an embedded realm; both must
/// print the same.
fn run(tree: &Tree, access: Access, body: &str) -> String {
    let main = tree.0.join("app").join("main.js");
    let source = format!("{PRELUDE}\n(async () => {{ {body} }})();");
    std::fs::write(&main, &source).unwrap();
    let app = tree.0.join("app");
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let path = main.to_string_lossy().into_owned();
            let out = Capture::default();
            let mut own = Runtime::with_access(access.clone());
            own.engine().ctx().op_state().put(ConsoleOut {
                out: Box::new(out.clone()),
                err: Box::new(out.clone()),
            });
            own.set_process_args("host", &[], &[path.clone()]);
            if let Err(e) = own.run_main(&path) {
                panic!("{e}\n{}", out.text());
            }
            let guest_out = Capture::default();
            let mut guest = Runtime::new_embedded(Embedding {
                argv: vec!["host".into(), path.clone()],
                env: Vec::new(),
                cwd: app,
                stdin: Box::new(std::io::empty()),
                stdout: SharedWriter::new(guest_out.clone()),
                stderr: SharedWriter::new(guest_out.clone()),
                interrupt: Arc::new(AtomicBool::new(false)),
                live_object_limit: None,
                spawner: None,
                access,
            });
            guest.run_embedded_main(&path);
            assert_eq!(
                out.text(),
                guest_out.text(),
                "a program with its own process and a guest differ"
            );
            out.text()
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn capabilities() {
    let tree = Tree::new();
    let body = "
        await tryIt('exec', () => require('child_process').execSync('echo hi'));
        await tryIt('spawn', () => new Promise((ok, no) => require('child_process').spawn('echo').on('error', no).on('exit', ok)));
        await tryIt('kill', () => process.kill(1, 0));
        await tryIt('dlopen', () => process.dlopen({ exports: {} }, __dirname + '/x.node'));
        await tryIt('sqlite', () => new (require('node:sqlite').DatabaseSync)(':memory:'));
        await tryIt('fetch', () => fetch('http://127.0.0.1:9/').catch((e) => { throw e.cause ?? e; }));
        await tryIt('connect', () => new Promise((ok, no) => require('net').connect(9, '127.0.0.1').on('error', no).on('connect', ok)));
        await tryIt('listen', () => new Promise((ok, no) => require('net').createServer().on('error', no).listen(0, '127.0.0.1', ok)));
        await tryIt('udp', () => new Promise((ok, no) => require('dgram').createSocket('udp4').on('error', no).bind(0, '127.0.0.1', ok)));
        await tryIt('lookup', () => require('dns').promises.lookup('localhost'));
        await tryIt('websocket', () => new WebSocket('ws://127.0.0.1:9/'));
        await tryIt('hostname', () => require('os').hostname());
        await tryIt('env', () => Object.keys(process.env).length);
    ";
    let out = run(&tree, tree.folder(), body);
    for line in out.lines() {
        let (name, got) = line.split_once(": ").unwrap();
        let want = match name {
            "env" => "0",
            "fetch" => "this runtime does not allow access to: net",
            "connect" | "listen" | "udp" | "lookup" => "EACCES",
            _ => "ERR_ACCESS_DENIED",
        };
        assert_eq!(got, want, "{name}\n{out}");
    }
    assert_eq!(out.lines().count(), 13, "{out}");

    let body = "await tryIt('listen', () => new Promise((ok, no) => {
            const s = require('net').createServer().on('error', no).listen(0, '127.0.0.1', () => s.close(() => ok('listened')));
        }));
        await tryIt('unix', () => new Promise((ok, no) => require('net').connect('/tmp/x').on('error', no)));";
    let out = run(&tree, tree.folder().allow(Caps::NET), body);
    assert_eq!(out, "listen: listened\nunix: EACCES");
}

#[cfg(unix)]
#[test]
fn a_socket_of_the_host_cannot_be_adopted() {
    use std::os::fd::AsRawFd;
    let tree = Tree::new();
    let (host, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let body = format!(
        "await tryIt('fd', () => new (require('net').Socket)({{ fd: {} }}));",
        host.as_raw_fd()
    );
    assert_eq!(
        run(&tree, tree.folder().allow(Caps::NET), &body),
        "fd: EACCES"
    );
}

#[test]
fn one_folder() {
    let tree = Tree::new();
    let body = "
        const fs = require('fs'), path = require('path');
        const at = (p) => path.join(__dirname, p);
        await tryIt('read', () => fs.readFileSync(at('data.txt'), 'utf8'));
        await tryIt('read async', () => fs.promises.readFile(at('data.txt'), 'utf8'));
        await tryIt('write', () => { fs.writeFileSync(at('new.txt'), 'new'); return fs.readFileSync(at('new.txt'), 'utf8'); });
        await tryIt('stream', async () => {
            let s = ''; for await (const c of fs.createReadStream(at('new.txt'))) s += c; return s;
        });
        await tryIt('remove', () => { fs.unlinkSync(at('new.txt')); return fs.existsSync(at('new.txt')); });
        await tryIt('chdir', () => { process.chdir(__dirname); return fs.readFileSync('data.txt', 'utf8'); });
        await tryIt('require', () => require('./lib.js'));
        await tryIt('import', async () => (await import('./lib.mjs')).default);
        await tryIt('worker', () => new Promise((ok, no) =>
            new (require('worker_threads').Worker)(at('worker.js')).on('message', ok).on('error', no)));
    ";
    let out = run(&tree, tree.folder(), body);
    assert_eq!(
        out,
        "read: data\nread async: data\nwrite: new\nstream: new\nremove: false\nchdir: data\nrequire: lib\nimport: lib\n\
         worker: data,EACCES,ERR_ACCESS_DENIED"
    );

    let body = "
        const fs = require('fs'), path = require('path');
        const out = (p) => path.join(__dirname, '..', p);
        const no = async (name, f) => tryIt(name, async () => { await f(); return 'ALLOWED'; });
        await no('read', () => fs.readFileSync(out('secret.txt')));
        await no('read relative', () => fs.readFileSync(__dirname + '/../secret.txt'));
        await no('read async', () => fs.promises.readFile(out('secret.txt')));
        await no('read callback', () => new Promise((ok, bad) => fs.readFile(out('secret.txt'), (e, d) => e ? bad(e) : ok(d))));
        await no('open', () => fs.openSync(out('secret.txt')));
        await no('stat', () => fs.statSync(out('secret.txt')));
        await no('list', () => fs.readdirSync(out('.')));
        await no('write', () => fs.writeFileSync(out('new.txt'), ''));
        await no('append', () => fs.promises.appendFile(out('secret.txt'), 'x'));
        await no('mkdir', () => fs.mkdirSync(out('dir')));
        await no('rename in', () => fs.renameSync(out('secret.txt'), path.join(__dirname, 'mine.txt')));
        await no('rename out', () => fs.renameSync(path.join(__dirname, 'data.txt'), out('new.txt')));
        await no('copy', () => fs.copyFileSync(out('secret.txt'), path.join(__dirname, 'mine.txt')));
        await no('hard link', () => fs.linkSync(out('secret.txt'), path.join(__dirname, 'mine.txt')));
        await no('symlink', () => fs.symlinkSync(out('secret.txt'), path.join(__dirname, 'mine.txt')));
        await no('chdir', () => process.chdir(out('.')));
        await no('snapshot', () => require('v8').writeHeapSnapshot(out('new.heapsnapshot')));
        for (const fd of [3, 4, 5, 6, 7, 8]) await no('fd', () => fs.fstatSync(fd));
        await no('require', () => require('../secret.js'));
        await no('import', () => import('../secret.mjs'));
        await no('resolve', () => require.resolve('../secret.js'));
    ";
    let out = run(&tree, tree.folder(), body);
    assert!(!out.contains("ALLOWED"), "{out}");
    assert_eq!(out.lines().count(), 26, "{out}");
    let mut left: Vec<String> = std::fs::read_dir(&tree.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["app", "secret.js", "secret.mjs", "secret.txt"]);
    assert_eq!(
        std::fs::read_to_string(tree.0.join("secret.txt")).unwrap(),
        "secret"
    );
}

#[test]
fn full_access_is_the_default() {
    let tree = Tree::new();
    let body = "
        await tryIt('read', () => require('fs').readFileSync(__dirname + '/../secret.txt', 'utf8'));
        await tryIt('require', () => require('../secret.js'));
        await tryIt('import', async () => (await import('../secret.mjs')).default);
        await tryIt('exec', () => require('child_process').execSync('echo hi').toString().trim());";
    assert_eq!(
        run(&tree, Access::full(), body),
        "read: secret\nrequire: secret\nimport: secret\nexec: hi"
    );
}
