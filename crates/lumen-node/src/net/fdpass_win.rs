//! The `child_process` IPC channel on Windows: a duplex overlapped named pipe whose ends are C
//! runtime descriptors (the parent's from the spawn, the child's from `NODE_CHANNEL_FD`, filled in
//! by its CRT as libuv arranges it). The channel carries bytes only: sending a handle over it is
//! refused with `ENOTSUP`, and nothing ever arrives with a read.

use super::*;

fn fd_arg(n: Option<f64>) -> Option<i32> {
    n.filter(|n| *n >= 0.0 && *n <= i32::MAX as f64 && n.fract() == 0.0)
        .map(|n| n as i32)
}

fn not_supported(syscall: &'static str) -> NetErr {
    NetErr {
        code: "ENOTSUP",
        syscall,
        message: "sending handles over the IPC channel is not supported on Windows".to_string(),
        address: None,
        port: None,
        errno: None,
    }
}

/// `(fd)` — take ownership of an IPC channel end. Returns `{ type: 'pipe', server: false, desc }`.
pub(super) fn adopt_fd(ctx: &mut Ctx, fd: f64) -> Result<Value, OpError> {
    let Some(fd) = fd_arg(Some(fd)) else {
        return Err(NativeError::type_error("adoptFd: fd must be a non-negative integer").into());
    };
    let pipe = crate::win_pipe::PipeStream::adopt_crt_fd(fd)
        .map_err(|e| OpError::from(net_error(&net_err("open", &e, None))))?;
    let desc = register_stream(ctx, NetStream::Pipe(pipe))?;
    let o = Value::Obj(ctx.new_object());
    let _ = ctx.set_member(&o, "type", Value::str("pipe"));
    let _ = ctx.set_member(&o, "server", Value::Bool(false));
    let desc = ctx.make_array(desc);
    let _ = ctx.set_member(&o, "desc", desc);
    Ok(o)
}

pub(super) fn socket_fd(_c: &mut Ctx, _sid: u64) -> f64 {
    -1.0
}
pub(super) fn server_fd(_c: &mut Ctx, _sid: u64) -> f64 {
    -1.0
}
pub(super) fn udp_fd(_c: &mut Ctx, _sid: u64) -> f64 {
    -1.0
}
pub(super) fn release(_c: &mut Ctx, _sid: u64) {}

type MsgResult = Result<Vec<u8>, NetErr>;

/// `(socketId, resolve, reject)` — read from the channel. Resolves `(bytes, [])`, or `(null, [])`
/// at EOF. Pipe reads block a dedicated thread (see `pipe_read`).
pub(super) fn read_msg(
    ctx: &mut Ctx,
    sid: u64,
    resolve: Value,
    reject: Value,
) -> Result<(), OpError> {
    let (resolve, reject) = take_resolve_reject(Some(&resolve), Some(&reject))?;
    let found = ctx
        .host_mut::<NetRegistry>()
        .and_then(|r| r.sockets.get(&sid))
        .map(|e| (e.stream.clone(), e.unref));
    let Some((stream, unref)) = found else {
        let empty = ctx.make_array(Vec::new());
        enqueue(ctx, resolve, vec![Value::Null, empty]);
        return Ok(());
    };
    let id = lumen_host::register_task(ctx, resolve, Some(reject), decode_msg);
    if unref {
        ctx.host_mut::<TaskRegistry>()
            .expect("registry")
            .set_unref(id);
    }
    if let Some(e) = ctx
        .host_mut::<NetRegistry>()
        .and_then(|r| r.sockets.get_mut(&sid))
    {
        e.pending = Some(id);
    }
    completions(ctx).run_blocking(id, move || {
        let mut buf = vec![0u8; READ_CHUNK];
        let mut s: &NetStream = &stream;
        let result: MsgResult = match s.read(&mut buf) {
            Ok(n) => {
                buf.truncate(n);
                Ok(trimmed(buf))
            }
            Err(e) => Err(net_err("read", &e, None)),
        };
        Box::new(result)
    });
    Ok(())
}

fn decode_msg(ctx: &mut Ctx, payload: Box<dyn std::any::Any + Send>) -> Result<Vec<Value>, Value> {
    match *payload.downcast::<MsgResult>().expect("readMsg payload") {
        Ok(bytes) => {
            let fds = ctx.make_array(Vec::new());
            if bytes.is_empty() {
                Ok(vec![Value::Null, fds])
            } else {
                Ok(vec![uint8array_owned(ctx, bytes)?, fds])
            }
        }
        Err(e) => Err(net_error_value(ctx, &e)),
    }
}

/// `(socketId, bytes, fd)` — `uv_try_write` for the channel, as net sockets do it on Windows (see
/// [`try_write`]): a first slice goes out synchronously, so a `process.send(m)` right before
/// `process.exit()` still arrives. A handle never goes out (0), so the queued write reports why.
pub(super) fn try_send_msg(ctx: &mut Ctx, sid: u64, data: &[u8], pass: Option<f64>) -> f64 {
    if fd_arg(pass).is_some() {
        return 0.0;
    }
    let stream = ctx
        .host_mut::<NetRegistry>()
        .and_then(|r| r.sockets.get(&sid))
        .map(|e| e.stream.clone());
    stream.map_or(0.0, |stream| try_write(&stream, data) as f64)
}

/// `(socketId, bytes, fd, resolve, reject)` — write all bytes on a dedicated thread; the channel
/// glue keeps one write in flight, so writes complete in order.
pub(super) fn write_msg(
    ctx: &mut Ctx,
    sid: u64,
    data: Vec<u8>,
    pass: Option<f64>,
    resolve: Value,
    reject: Value,
) -> Result<(), OpError> {
    let (resolve, reject) = take_resolve_reject(Some(&resolve), Some(&reject))?;
    if fd_arg(pass).is_some() {
        let err = net_error_value(ctx, &not_supported("write"));
        enqueue(ctx, reject, vec![err]);
        return Ok(());
    }
    let stream = ctx
        .host_mut::<NetRegistry>()
        .and_then(|r| r.sockets.get(&sid))
        .map(|e| e.stream.clone());
    let Some(stream) = stream else {
        let e = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let err = net_error_value(ctx, &net_err("write", &e, None));
        enqueue(ctx, reject, vec![err]);
        return Ok(());
    };
    pipe_write(ctx, stream, data, resolve, reject)
}

pub(super) fn guess_handle(_fd: Option<f64>) -> &'static str {
    "UNKNOWN"
}

pub(super) fn dup_fd(_fd: Option<f64>) -> f64 {
    -1.0
}

/// `(fd)` — close an IPC channel end nobody adopted.
pub(super) fn close_fd(fd: Option<f64>) {
    if let Some(fd) = fd_arg(fd) {
        crate::win_pipe::close_crt_fd(fd);
    }
}
