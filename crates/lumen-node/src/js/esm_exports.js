// The named exports of each builtin's ESM form (`import { readFile } from "node:fs"`), by
// builtin. The builtins load on first use (see build.rs `LAZY`), so their keys cannot be read
// at startup; this table stands in for `Object.keys` of each, and a test
// (lumen-runtime/tests/esm_builtin_exports.rs) keeps it equal to them. `process` is not here
// (see PROCESS_EXPORTS below).
const __ESM_EXPORTS = {
  "sqlite": "DatabaseSync StatementSync constants",
  "util/types": "isExternal isProxy isKeyObject isDate isRegExp isArgumentsObject isNativeError isMap isSet isMapIterator isSetIterator isWeakMap isWeakSet isPromise isGeneratorFunction isAsyncFunction isGeneratorObject isModuleNamespaceObject isNumberObject isStringObject isBooleanObject isSymbolObject isBigIntObject isBoxedPrimitive isArrayBuffer isSharedArrayBuffer isAnyArrayBuffer isDataView isArrayBufferView isTypedArray isUint8Array isUint8ClampedArray isUint16Array isUint32Array isInt8Array isInt16Array isInt32Array isFloat16Array isFloat32Array isFloat64Array isBigInt64Array isBigUint64Array isCryptoKey",
  "buffer": "Buffer SlowBuffer constants kMaxLength kStringMaxLength INSPECT_MAX_BYTES atob btoa Blob File isAscii isUtf8 transcode resolveObjectURL",
  "path": "sep delimiter isAbsolute normalize join resolve dirname basename extname parse format relative matchesGlob toNamespacedPath _makeLong posix win32",
  "os": "EOL platform arch type release version homedir tmpdir hostname endianness cpus availableParallelism machine networkInterfaces getPriority setPriority totalmem freemem uptime loadavg userInfo constants devNull",
  "fs": "appendFile appendFileSync access accessSync chown chownSync chmod chmodSync close closeSync copyFile copyFileSync cp cpSync createReadStream createWriteStream exists existsSync fchown fchownSync fchmod fchmodSync fdatasync fdatasyncSync fstat fstatSync fsync fsyncSync ftruncate ftruncateSync futimes futimesSync globSync lchown lchownSync lchmod lchmodSync link linkSync lstat lstatSync lutimes lutimesSync mkdir mkdirSync mkdtemp mkdtempSync open openSync openAsBlob readdir readdirSync read readSync readv readvSync readFile readFileSync readlink readlinkSync realpath realpathSync rename renameSync rm rmSync rmdir rmdirSync stat statfs statSync statfsSync symlink symlinkSync truncate truncateSync unwatchFile unlink unlinkSync utimes utimesSync watch watchFile writeFile writeFileSync write writeSync writev writevSync Dirent Stats ReadStream WriteStream FileReadStream FileWriteStream _toUnixTimestamp Dir opendir opendirSync F_OK R_OK W_OK X_OK constants promises",
  "module": "Module SourceMap builtinModules constants createRequire isBuiltin syncBuiltinESMExports findSourceMap getSourceMapsSupport setSourceMapsSupport findPackageJSON register registerHooks stripTypeScriptTypes enableCompileCache getCompileCacheDir flushCompileCache runMain _extensions _pathCache _debug _findPath _nodeModulePaths _resolveFilename _resolveLookupPaths _load _initPaths _preloadModules _cache globalPaths",
  "events": "EventEmitter usingDomains captureRejectionSymbol errorMonitor captureRejections defaultMaxListeners setMaxListeners init listenerCount once on getEventListeners getMaxListeners addAbortListener EventEmitterAsyncResource",
  "util": "inherits inspect format formatWithOptions deprecate promisify callbackify types isArray isDate isRegExp isError isFunction isString isNumber isBoolean isNull isNullOrUndefined isUndefined isObject isPrimitive isBuffer isSymbol _extend isDeepStrictEqual log debuglog debug parseArgs parseEnv styleText stripVTControlCharacters toUSVString diff getSystemErrorName getSystemErrorMessage getSystemErrorMap aborted transferableAbortController transferableAbortSignal getCallSite getCallSites _errnoException _exceptionWithHostPort MIMEType MIMEParams TextEncoder TextDecoder",
  "sys": "inherits inspect format formatWithOptions deprecate promisify callbackify types isArray isDate isRegExp isError isFunction isString isNumber isBoolean isNull isNullOrUndefined isUndefined isObject isPrimitive isBuffer isSymbol _extend isDeepStrictEqual log debuglog debug parseArgs parseEnv styleText stripVTControlCharacters toUSVString diff getSystemErrorName getSystemErrorMessage getSystemErrorMap aborted transferableAbortController transferableAbortSignal getCallSite getCallSites _errnoException _exceptionWithHostPort MIMEType MIMEParams TextEncoder TextDecoder",
  "console": "log info debug warn error dirxml dir trace assert clear count countReset group groupCollapsed groupEnd time timeEnd timeLog timeStamp profile profileEnd table createTask Console context",
  "timers": "Timeout Immediate setTimeout clearTimeout setInterval clearInterval setImmediate clearImmediate active _unrefActive enroll unenroll promises",
  "timers/promises": "setTimeout setImmediate setInterval scheduler",
  "crypto": "argon2 argon2Sync createHash createHmac Hash Hmac hash getHashes pbkdf2 pbkdf2Sync hkdf hkdfSync scrypt scryptSync randomBytes randomFill randomFillSync randomInt randomUUID getRandomValues timingSafeEqual KeyObject createSecretKey generateKey generateKeySync createCipheriv createDecipheriv Cipheriv Decipheriv getCiphers getCurves getCipherInfo getFips setFips secureHeapUsed constants webcrypto subtle sign verify createSign createVerify Sign Verify privateEncrypt privateDecrypt publicEncrypt publicDecrypt createPublicKey createPrivateKey generateKeyPair generateKeyPairSync DiffieHellman DiffieHellmanGroup ECDH createDiffieHellman createDiffieHellmanGroup createECDH getDiffieHellman diffieHellman checkPrime checkPrimeSync generatePrime generatePrimeSync X509Certificate Certificate setEngine",
  "querystring": "unescapeBuffer unescape escape stringify encode parse decode",
  "url": "Url parse resolve resolveObject format URL URLSearchParams domainToASCII domainToUnicode pathToFileURL fileURLToPath urlToHttpOptions",
  "net": "_createServerHandle _normalizeArgs _setSimultaneousAccepts BlockList SocketAddress connect createConnection createServer isIP isIPv4 isIPv6 Server Socket Stream getDefaultAutoSelectFamily setDefaultAutoSelectFamily getDefaultAutoSelectFamilyAttemptTimeout setDefaultAutoSelectFamilyAttemptTimeout",
  "assert": "fail AssertionError ok equal notEqual deepEqual notDeepEqual deepStrictEqual notDeepStrictEqual strictEqual notStrictEqual throws rejects doesNotThrow doesNotReject ifError match doesNotMatch CallTracker strict",
  "assert/strict": "fail AssertionError ok equal notEqual deepEqual notDeepEqual deepStrictEqual notDeepStrictEqual strictEqual notStrictEqual throws rejects doesNotThrow doesNotReject ifError match doesNotMatch CallTracker strict",
  "string_decoder": "StringDecoder",
  "tty": "isatty ReadStream WriteStream",
  "async_hooks": "AsyncResource asyncWrapProviders executionAsyncId triggerAsyncId executionAsyncResource createHook AsyncLocalStorage",
  "zlib": "gzipSync gzip Gzip createGzip gunzipSync gunzip Gunzip createGunzip deflateSync deflate Deflate createDeflate inflateSync inflate Inflate createInflate deflateRawSync deflateRaw DeflateRaw createDeflateRaw inflateRawSync inflateRaw InflateRaw createInflateRaw brotliCompressSync brotliCompress BrotliCompress createBrotliCompress brotliDecompressSync brotliDecompress BrotliDecompress createBrotliDecompress zstdCompressSync zstdCompress ZstdCompress createZstdCompress zstdDecompressSync zstdDecompress ZstdDecompress createZstdDecompress unzipSync unzip Unzip createUnzip crc32 constants codes",
  "stream": "isDestroyed isDisturbed isErrored isReadable isWritable Readable Writable Duplex Transform PassThrough duplexPair pipeline addAbortSignal finished destroy compose setDefaultHighWaterMark getDefaultHighWaterMark promises Stream _isArrayBufferView _isUint8Array _uint8ArrayToBuffer",
  "stream/web": "ReadableStream ReadableStreamDefaultReader ReadableStreamBYOBReader ReadableStreamDefaultController ReadableByteStreamController ReadableStreamBYOBRequest WritableStream WritableStreamDefaultWriter WritableStreamDefaultController TransformStream TransformStreamDefaultController ByteLengthQueuingStrategy CountQueuingStrategy TextEncoderStream TextDecoderStream CompressionStream DecompressionStream",
  "stream/promises": "finished pipeline",
  "stream/consumers": "arrayBuffer blob buffer json text",
  "http": "_connectionListener METHODS STATUS_CODES Agent ClientRequest IncomingMessage OutgoingMessage Server ServerResponse createServer validateHeaderName validateHeaderValue get request setMaxIdleHTTPParsers maxHeaderSize globalAgent WebSocket MessageEvent CloseEvent",
  "https": "Agent globalAgent Server createServer get request",
  "http2": "constants sensitiveHeaders getDefaultSettings getPackedSettings getUnpackedSettings createServer createSecureServer connect Http2ServerRequest Http2ServerResponse",
  "perf_hooks": "performance Performance PerformanceEntry PerformanceMark PerformanceMeasure PerformanceResourceTiming PerformanceObserver PerformanceObserverEntryList constants createHistogram monitorEventLoopDelay",
  "fs/promises": "access copyFile cp open opendir rename truncate rm rmdir mkdir readdir readlink symlink lstat stat statfs link unlink chmod lchmod lchown chown utimes lutimes realpath mkdtemp writeFile appendFile readFile watch constants",
  "path/posix": "sep delimiter isAbsolute normalize join resolve dirname basename extname parse format relative matchesGlob toNamespacedPath _makeLong posix win32",
  "path/win32": "sep delimiter isAbsolute normalize join resolve dirname basename extname parse format relative matchesGlob toNamespacedPath _makeLong posix win32",
  "child_process": "spawn exec execFile execFileSync execSync spawnSync fork _forkChild ChildProcess",
  "dns": "lookup lookupService getServers setServers setDefaultResultOrder getDefaultResultOrder Resolver resolve reverse resolve4 resolve6 resolveCname resolveNs resolveMx resolveTxt resolvePtr resolveSoa resolveSrv resolveNaptr resolveCaa resolveTlsa resolveAny ADDRCONFIG ALL V4MAPPED NODATA FORMERR SERVFAIL NOTFOUND NOTIMP REFUSED BADQUERY BADNAME BADFAMILY BADRESP CONNREFUSED TIMEOUT EOF FILE NOMEM DESTRUCTION BADSTR BADFLAGS NONAME BADHINTS NOTINITIALIZED LOADIPHLPAPI ADDRGETNETWORKPARAMS CANCELLED promises",
  "dns/promises": "lookup lookupService getServers setServers setDefaultResultOrder getDefaultResultOrder Resolver NODATA FORMERR SERVFAIL NOTFOUND NOTIMP REFUSED BADQUERY BADNAME BADFAMILY BADRESP CONNREFUSED TIMEOUT EOF FILE NOMEM DESTRUCTION BADSTR BADFLAGS NONAME BADHINTS NOTINITIALIZED LOADIPHLPAPI ADDRGETNETWORKPARAMS CANCELLED resolve reverse resolve4 resolve6 resolveCname resolveNs resolveMx resolveTxt resolvePtr resolveSoa resolveSrv resolveNaptr resolveCaa resolveTlsa resolveAny",
  "v8": "serialize deserialize Serializer Deserializer DefaultSerializer DefaultDeserializer getHeapStatistics getHeapSpaceStatistics getHeapCodeStatistics getCppHeapStatistics isStringOneByteRepresentation cachedDataVersionTag GCProfiler promiseHooks startupSnapshot setFlagsFromString setHeapSnapshotNearHeapLimit takeCoverage stopCoverage queryObjects getHeapSnapshot writeHeapSnapshot",
  "inspector": "open close url waitForDebugger console Network Session",
  "inspector/promises": "open close url waitForDebugger console Network Session",
  "worker_threads": "isMainThread isInternalThread threadId parentPort workerData SHARE_ENV resourceLimits Worker MessageChannel MessagePort BroadcastChannel markAsUntransferable isMarkedAsUntransferable markAsUncloneable moveMessagePortToContext postMessageToThread receiveMessageOnPort setEnvironmentData getEnvironmentData",
  "readline": "createInterface Interface clearLine clearScreenDown cursorTo moveCursor emitKeypressEvents promises",
  "readline/promises": "createInterface Interface Readline",
  "test": "skip todo only test it describe before after beforeEach afterEach mock run",
  "test/reporters": "dot junit lcov spec tap",
  "tls": "connect createServer TLSSocket Server createSecurePair createSecureContext SecureContext checkServerIdentity convertALPNProtocols getCiphers getCACertificates rootCertificates CLIENT_RENEG_LIMIT CLIENT_RENEG_WINDOW DEFAULT_CIPHERS DEFAULT_ECDH_CURVE DEFAULT_MIN_VERSION DEFAULT_MAX_VERSION",
  "diagnostics_channel": "channel hasSubscribers subscribe unsubscribe tracingChannel Channel",
  "domain": "Domain create createDomain active _stack",
  "trace_events": "createTracing getEnabledCategories",
  "vm": "Script compileFunction constants createContext createScript isContext measureMemory runInContext runInNewContext runInThisContext",
  "repl": "REPLServer start writer Recoverable REPL_MODE_SLOPPY REPL_MODE_STRICT",
  "cluster": "_events _eventsCount _maxListeners isPrimary isMaster isWorker workers settings SCHED_NONE SCHED_RR schedulingPolicy Worker setupPrimary setupMaster fork disconnect",
  "dgram": "Socket createSocket _createSocketHandle",
  "wasi": "WASI",
};

// `process` is populated (env/argv/…) by the runtime *after* this glue runs, so enumerating its
// keys here would miss them. Emit a fixed superset of its named exports instead; each reads the
// live `process` object at import time (missing ones are harmless `undefined`).
const PROCESS_EXPORTS = [
  "env", "argv", "argv0", "execArgv", "execPath", "platform", "arch", "pid", "ppid",
  "version", "versions", "cwd", "chdir", "exit", "exitCode", "nextTick", "hrtime",
  "stdout", "stderr", "stdin", "title", "on", "once", "off", "emit", "emitWarning",
  "memoryUsage", "uptime", "features", "release", "config", "kill", "umask",
  "allowedNodeEnvironmentFlags", "setSourceMapsEnabled",
];
__ESM_EXPORTS.process = PROCESS_EXPORTS.join(" ");
for (const name of Object.keys(__ESM_EXPORTS)) {
  if (!__builtins.has(name)) delete __ESM_EXPORTS[name];
}
__internals.set("esmExportLists", __ESM_EXPORTS);
