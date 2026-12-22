//! What a script reaches when its embedder allows less than everything.

use lumen_os::access::{Access, Caps};
use lumen_os::vfs::{MemFs, OsFs, Restricted};
use lumen_py::{Interp, Output, StdPlatform};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

struct Capture(Rc<RefCell<Vec<u8>>>);

impl Output for Capture {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().extend_from_slice(bytes);
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().extend_from_slice(bytes);
    }
}

/// An interpreter with a helper that tells how a call ended, and what it printed.
struct Script(Interp, Rc<RefCell<Vec<u8>>>);

const TRIED: &str = "\
import errno
def tried(f, *args, **kwargs):
    try:
        f(*args, **kwargs)
    except PermissionError as e:
        assert isinstance(e, OSError) and e.errno == errno.EACCES, repr(e)
        return 'denied'
    except OSError as e:
        return errno.errorcode.get(e.errno, e.errno)
    except Exception as e:
        return type(e).__name__
    return 'ok'
def denied(*calls):
    for f, *args in calls:
        got = tried(f, *args)
        assert got == 'denied', (f, got)
import builtins
builtins.tried, builtins.denied = tried, denied
";

impl Script {
    fn new(access: &Access) -> Script {
        let out = Rc::new(RefCell::new(Vec::new()));
        let mut it = Interp::with_platform(Box::new(StdPlatform::with_access(access)));
        it.set_output(Box::new(Capture(out.clone())));
        let mut script = Script(it, out);
        assert_eq!(script.run(TRIED), "");
        script
    }

    fn run(&mut self, src: &str) -> String {
        let code = self.0.run_source(src, "<script>");
        self.0.flush_out();
        let out = String::from_utf8(std::mem::take(&mut *self.1.borrow_mut())).unwrap();
        assert_eq!(code, 0, "{out}");
        out.replace("\r\n", "\n")
    }
}

fn run(access: Access, src: impl Into<String>) -> String {
    let src = src.into();
    let thread = std::thread::Builder::new().stack_size(1 << 26);
    thread.spawn(move || Script::new(&access).run(&src)).unwrap().join().unwrap()
}

/// A folder for one test with an `inside` folder, a file in it and one next to it.
fn folder(name: &str) -> (PathBuf, Access) {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("py-access-{name}"));
    let inside = base.join("inside");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::write(base.join("secret.txt"), "secret").unwrap();
    std::fs::write(base.join("hidden_module.py"), "SECRET = 1\n").unwrap();
    std::fs::write(inside.join("a.txt"), "inside").unwrap();
    let fs = Restricted::folder(Arc::new(OsFs), &inside.to_string_lossy()).unwrap();
    (base, Access::none().with_files(Arc::new(fs)))
}

const IMPORTS: &str = "\
import os, tempfile, pathlib, shutil, logging, threading, json, queue, platform
import concurrent.futures, urllib.parse, tarfile, zipfile, uuid, glob, sysconfig
";

#[test]
fn plain_code_and_imports_need_nothing() {
    let src = format!(
        "{IMPORTS}
print(json.dumps({{'n': sum(range(10))}}), os.path.expanduser('~'), platform.system() != '')
seen = []
t = threading.Thread(target=lambda: seen.append(1))
t.start(); t.join()
with concurrent.futures.ThreadPoolExecutor() as pool:
    seen += pool.map(lambda n: n * 2, [1, 2])
print(seen, os.getpid() > 0, len(os.urandom(4)), (os.cpu_count() or 1) > 0)
if hasattr(os, 'WNOHANG'):  # subprocess needs it
    assert platform.platform() and platform.node() == ''
"
    );
    assert_eq!(run(Access::none(), src), "{\"n\": 45} ~ True\n[1, 2, 4] True 4 True\n");
}

#[cfg(unix)]
#[test]
fn sockets_and_event_loops_import_without_the_network() {
    let src = "\
import socket, select, selectors, asyncio, http.client, urllib.request, socketserver, signal
import subprocess, multiprocessing
async def main():
    await asyncio.sleep(0.01)
    r = await asyncio.gather(asyncio.to_thread(lambda: 1), asyncio.sleep(0, 2))
    loop = asyncio.get_running_loop()
    loop.call_later(0.01, print, 'later')
    await asyncio.sleep(0.05)
    return r
print(asyncio.run(main()))
a, b = socket.socketpair()
with selectors.DefaultSelector() as sel:
    sel.register(b, selectors.EVENT_READ)
    a.send(b'x')
    print(len(sel.select(1)), b.recv(4))
r, w = __import__('os').pipe()
__import__('os').write(w, b'pipe')
print(select.select([r], [], [], 1)[0] == [r], __import__('os').read(r, 9))
denied((socket.socket,), (socket.getaddrinfo, 'localhost', 80), (socket.gethostbyname, 'localhost'),
       (socket.gethostname,), (a.connect, '/tmp/x'), (a.sendto, b'x', '/tmp/x'))
print(socket.htons(1) in (1, 256), socket.inet_aton('127.0.0.1'))
";
    let expected = "later\n[1, 2]\n1 b'x'\nTrue b'pipe'\nTrue b'\\x7f\\x00\\x00\\x01'\n";
    assert_eq!(run(Access::none(), src), expected);
}

#[cfg(unix)]
#[test]
fn the_network_alone_runs_a_server() {
    let src = "\
import asyncio, socket
async def echo(reader, writer):
    writer.write((await reader.read(9)).upper())
    await writer.drain()
    writer.close()
async def main():
    server = await asyncio.start_server(echo, '127.0.0.1', 0)
    port = server.sockets[0].getsockname()[1]
    reader, writer = await asyncio.open_connection('127.0.0.1', port)
    writer.write(b'hello')
    print(await reader.read())
    writer.close()
    server.close()
asyncio.run(main())
s = socket.socket(socket.AF_UNIX)
denied((s.bind, '/tmp/lumen-access.sock'), (s.connect, '/var/run/docker.sock'))
";
    assert_eq!(run(Access::none().allow(Caps::NET), src), "b'HELLO'\n");
}

#[test]
fn each_capability_guards_its_calls() {
    let src = "\
import os, signal, sys, _imp, _testcapi, mmap
denied(
    (os.fork,), (os.system, 'exit'), (os.kill, 0, 0), (os.waitpid, -1, 0), (os._exit, 7), (os.abort,),
    (os.execv, '/bin/true', ['true']), (signal.raise_signal, signal.SIGINT),
    (_testcapi.fatal_error, b'x'), (_imp.create_dynamic, None),
    (os.mkfifo, 'x'), (os.readv, 0, [bytearray(1)]), (os.dup2, 0, 1), (os.statvfs, '/'), (mmap.mmap, 0, 1),
    (os.umask, 0), (os.getlogin,), (os.setuid, 0), (os.nice, 0), (os.chroot, '/'), (os.unsetenv, 'HOME'),
    (os.environ.__setitem__, 'A', 'b'), (signal.signal, signal.SIGTERM, signal.SIG_IGN),
)
if sys.platform != 'windows':
    import fcntl, resource, subprocess, syslog, time, termios
    denied((fcntl.flock, 0, 1), (fcntl.fcntl, 0, 1), (resource.setrlimit, 7, (1, 1)), (syslog.syslog, 'x'),
           (time.clock_settime, 0, 0), (termios.tcgetattr, 0), (subprocess.run, ['true']))
try:
    os.system('exit')
except PermissionError as e:
    print(e.errno, e.strerror, e.permission)
";
    let out = run(Access::none(), src);
    assert_eq!(out, "13 this runtime does not allow access to: process process\n");
}

#[test]
fn a_folder_is_all_a_script_sees() {
    let (base, access) = folder("folder");
    let src = format!(
        "\
import io, os, pathlib, shutil, tempfile, glob
base = {base:?}
print(open('a.txt').read(), os.getcwd().endswith('inside'))
with open('b.txt', 'w') as f:
    f.write('new')
os.replace('b.txt', 'c.txt')
shutil.copy('c.txt', 'd.txt')
shutil.copy2('c.txt', 'e.txt')
pathlib.Path('e.txt').copy('f.txt')
print(sorted(n for n in os.listdir() if n.endswith('.txt')), pathlib.Path('f.txt').read_text(), glob.glob('a*'))
with os.scandir('.') as entries:
    print(sorted(e.name for e in entries if e.is_file() and e.stat().st_size == 6))
with io.FileIO('a.txt') as f:
    print(f.read(), os.fstat(f.fileno()).st_size)
if hasattr(os, 'O_NONBLOCK'):  # shutil.rmtree needs it
    with tempfile.TemporaryDirectory(dir='.') as d:
        os.mkdir(d + '/sub')
        pathlib.Path(d, 'sub', 'x').write_text('x')
os.makedirs('sub', exist_ok=True)
os.chdir('sub')
print(os.getcwd().endswith('sub'), open('../a.txt').read())
os.chdir('..')
for up in ['../secret.txt', base + '/secret.txt', 'sub/../../secret.txt', pathlib.Path(base, 'secret.txt')]:
    denied((open, up), (os.open, up, os.O_RDONLY), (io.FileIO, up), (os.stat, up), (shutil.copy, up, 'x'),
           (open, up, 'w'), (os.remove, up), (os.rename, 'a.txt', up), (os.truncate, up, 0))
    assert not os.path.exists(up)
denied((os.listdir, '..'), (os.scandir, base), (os.chdir, '..'), (os.mkdir, base + '/new'), (os.listdir, '/'))
for name in 'cdef':
    os.remove(name + '.txt')
",
        base = base.to_string_lossy()
    );
    let expected = "\
inside True
['a.txt', 'c.txt', 'd.txt', 'e.txt', 'f.txt'] new ['a.txt']
['a.txt']
b'inside' 6
True inside
";
    assert_eq!(run(access, src), expected);
    assert_eq!(std::fs::read_to_string(base.join("secret.txt")).unwrap(), "secret");
}

#[test]
fn modules_come_from_the_folder_or_the_bundle() {
    let (base, access) = folder("import");
    std::fs::write(base.join("inside/shown_module.py"), "VALUE = 2\n").unwrap();
    let src = format!(
        "\
import sys
sys.path[:0] = ['.', '..', {:?}]
import shown_module, json.decoder
print(shown_module.VALUE, tried(__import__, 'hidden_module'))
",
        base.to_string_lossy()
    );
    assert_eq!(run(access, src), "2 ModuleNotFoundError\n");
}

#[test]
fn files_in_memory_are_enough() {
    let fs = MemFs::with_fd_base(1 << 20);
    fs.insert("/data/a.txt", b"mem".to_vec(), 0o644, 0o755);
    let src = "\
import os, pathlib, tempfile
print(open('/data/a.txt').read(), os.listdir('/data'), tried(open, '/etc/passwd'))
os.mkdir('/tmp')
with tempfile.NamedTemporaryFile(dir='/tmp') as f:
    f.write(b'x')
pathlib.Path('/data/b').write_text('b')
print(pathlib.Path('/data/b').read_text())
";
    let out = run(Access::none().with_files(Arc::new(fs)), src);
    assert_eq!(out, "mem ['a.txt'] ENOENT\nb\n");
}

#[test]
fn the_environment_is_empty_but_works() {
    let src = "\
import os
print(len(os.environ), os.environ.get('PATH'), os.getenv('PATH', 'none'), dict(os.environ), 'PATH' in os.environ)
";
    assert_eq!(run(Access::none(), src), "0 None none {} False\n");
    assert_eq!(run(Access::none().allow(Caps::SYSTEM), "import os; print(len(os.environ) > 0)"), "True\n");
}

#[test]
fn full_access_is_the_process_itself() {
    let cwd = std::env::current_dir().unwrap();
    let src = format!(
        "\
import os, sys
print(os.getcwd() == {:?}, len(os.environ) > 0, tried(os.umask, os.umask(18)), os.stat('.').st_mode > 0)
if sys.platform != 'windows':
    r, w = os.pipe()
    os.write(w, b'hi')
    assert os.read(r, 9) == b'hi'
",
        cwd.to_string_lossy()
    );
    assert_eq!(run(Access::full(), src), "True True ok True\n");
}

#[cfg(unix)]
mod descriptors {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    /// Runs `src` with `fd`, a socket the host has open, and checks that it is untouched.
    fn with_host_socket(caps: Caps, src: &str) -> String {
        let (host, peer) = UnixStream::pair().unwrap();
        let (_, access) = folder("descriptors");
        let out = run(access.allow(caps), format!("fd = {}\n{src}", host.as_raw_fd()));
        host.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let read = |s: &UnixStream| std::io::Read::read(&mut &*s, &mut [0; 8]).unwrap_err().kind();
        assert_eq!(read(&host), std::io::ErrorKind::WouldBlock);
        assert_eq!(read(&peer), std::io::ErrorKind::WouldBlock);
        out
    }

    #[test]
    fn of_the_host_are_out_of_reach() {
        let src = "\
import os, socket, select, io, _socket, sys
calls = [
    (os.read, fd, 1), (os.write, fd, b'x'), (os.close, fd), (os.dup, fd), (os.fstat, fd), (os.lseek, fd, 0, 0),
    (os.fchmod, fd, 0), (os.fchown, fd, 0, 0), (os.chown, fd, 0, 0), (os.ftruncate, fd, 0), (os.fsync, fd),
    (os.listdir, fd), (os.scandir, fd), (os.fchdir, fd), (os.set_blocking, fd, False), (os.set_inheritable, fd, True),
    (os.sendfile, fd, fd, 0, 1), (io.FileIO, fd), (open, fd), (os.stat, 'x', ), (_socket.close, fd), (_socket.dup, fd),
    (select.select, [fd], [], [], 0),
]
if sys.platform == 'linux':
    calls += [(os.eventfd_write, fd, 1), (os.eventfd_read, fd), (os.copy_file_range, fd, fd, 1), (os.fdatasync, fd),
              (select.epoll().register, fd), (select.epoll.fromfd, fd), (os.timerfd_gettime, fd)]
for f, *args in calls:
    if args == ['x']:
        continue
    assert tried(f, *args) == 'EBADF', (f, tried(f, *args))
assert tried(os.stat, 'x', dir_fd=fd) == tried(os.open, 'x', 0, dir_fd=fd) == 'EBADF'
assert tried(socket.socket, fileno=fd) == 'EBADF' and not os.isatty(fd)
p = select.poll()
p.register(fd)
print(p.poll(0) == [(fd, select.POLLNVAL)])
os.closerange(3, 200)
";
        assert_eq!(with_host_socket(Caps::NONE, src), "True\n");
        assert_eq!(with_host_socket(Caps::NET | Caps::SYSTEM | Caps::PROCESS, src), "True\n");
    }

    #[test]
    fn of_directories_stay_in_the_folder() {
        let (_, access) = folder("dir-fd");
        let src = "\
import os, shutil
d = os.open('.', os.O_RDONLY)
f = os.open('a.txt', os.O_RDONLY, dir_fd=d)
print(os.read(f, 9), 'a.txt' in os.listdir(d))
denied((lambda: os.open('../secret.txt', os.O_RDONLY, dir_fd=d),), (lambda: os.stat('..', dir_fd=d),))
os.makedirs('tree/deep', exist_ok=True)
os.chdir('tree')
os.fchdir(d)
print(os.path.basename(os.getcwd()), os.path.exists('a.txt'))
shutil.rmtree('tree')
print(os.path.exists('tree'))
";
        assert_eq!(run(access, src), "b'inside' True\ninside True\nFalse\n");
    }

    /// A number that a script closed behind the back of a socket may be the host's by now.
    #[test]
    fn are_not_the_scripts_once_it_closed_them() {
        let body = || {
            let mut script = Script::new(&folder("reused").1);
            let src = "import socket, os, sys\nsys.a, sys.b = socket.socketpair()\nprint(sys.a.fileno())\nos.close(sys.a.fileno())\n";
            let number: i32 = script.run(src).trim().parse().unwrap();
            let mut hosts = Vec::new();
            while !hosts.iter().any(|(a, b): &(UnixStream, UnixStream)| [a.as_raw_fd(), b.as_raw_fd()].contains(&number)) {
                hosts.push(UnixStream::pair().unwrap());
                assert!(hosts.len() < 1000);
            }
            let src = "import sys\nfor f, *a in [(sys.a.send, b'x'), (sys.a.recv, 1), (sys.a.getsockname,), (sys.a.shutdown, 2), (sys.a.close,)]:\n    print(tried(f, *a))\n";
            assert_eq!(script.run(src), "EBADF\n".repeat(5));
            for (a, _) in &hosts {
                a.set_nonblocking(true).unwrap();
                let e = std::io::Read::read(&mut &*a, &mut [0; 1]).unwrap_err();
                assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock);
            }
        };
        std::thread::Builder::new().stack_size(1 << 26).spawn(body).unwrap().join().unwrap();
    }
}

#[test]
fn threads_and_subinterpreters_get_the_same_access() {
    let (base, access) = folder("sub");
    let src = format!(
        "\
import _xxsubinterpreters as subs, threading, os
secret = {:?}
threads = []
t = threading.Thread(target=lambda: threads.append((tried(open, secret), tried(os.system, 'exit'), open('a.txt').read())))
t.start(); t.join()
print(threads)
check = '''
import os
def tried(f, *args):
    try:
        f(*args)
    except PermissionError:
        return 'denied'
    return 'ok'
results = [tried(open, secret), tried(os.system, 'exit'), len(os.environ), open('a.txt').read()]
open('results.txt', 'w').write(repr(results))
'''
sub = subs.create()
subs.run_string(sub, check, dict(secret=secret))
subs.destroy(sub)
print(open('results.txt').read())
",
        base.join("secret.txt").to_string_lossy()
    );
    let expected = "[('denied', 'denied', 'inside')]\n['denied', 'denied', 0, 'inside']\n";
    assert_eq!(run(access, src), expected);
}

/// Interpreter and channel numbers are the process's: a restricted script must not run code in
/// an interpreter of one that may do more.
#[test]
fn interpreters_with_other_access_are_out_of_reach() {
    let body = || {
        let mut full = Script::new(&Access::full());
        let made = full.run(
            "import _xxsubinterpreters as subs, _xxinterpchannels as chans, sys\n\
             sys.keep = subs.create(), chans.create()\nprint(int(sys.keep[0]), int(sys.keep[1]))\n",
        );
        let (sub, channel) = made.trim().split_once(' ').unwrap();
        let mut script = Script::new(&Access::none());
        let out = script.run(&format!(
            "import _xxsubinterpreters as subs, _xxinterpchannels as chans\n\
             print(tried(subs.run_string, {sub}, 'pass'), tried(chans.send, {channel}, b'x'), len(subs.list_all()), chans.list_all())\n"
        ));
        assert_eq!(out, "RuntimeError ChannelNotFoundError 1 []\n");
    };
    std::thread::Builder::new().stack_size(1 << 26).spawn(body).unwrap().join().unwrap();
}
