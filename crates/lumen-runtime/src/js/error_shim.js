(() => {
    globalThis.onerror = null;
    globalThis.onunhandledrejection = null;
    const callOnerror = (error) => {
        const h = globalThis.onerror;
        if (typeof h !== 'function') return false;
        let message = '';
        try {
            message =
                error instanceof Error
                    ? `Uncaught ${error.name}: ${error.message}`
                    : `Uncaught ${String(error)}`;
        } catch {}
        try {
            return h.call(globalThis, message, '', 0, 0, error) === true;
        } catch {
            return false;
        }
    };
    const callOnunhandledrejection = (promise, reason) => {
        const h = globalThis.onunhandledrejection;
        if (typeof h !== 'function') return false;
        let prevented = false;
        const event = {
            type: 'unhandledrejection',
            promise,
            reason,
            cancelable: true,
            preventDefault() { prevented = true; },
            get defaultPrevented() { return prevented; },
        };
        try {
            h.call(globalThis, event);
        } catch {}
        return prevented;
    };
    const nodePolicy = globalThis.__lumen_node_error_policy;
    delete globalThis.__lumen_node_error_policy;
    if (typeof nodePolicy === 'function') {
        nodePolicy(callOnerror, callOnunhandledrejection);
    } else {
        globalThis.__lumen_fire_error = callOnerror;
        globalThis.__lumen_fire_rejection = callOnunhandledrejection;
    }
    const fire = globalThis.__lumen_fire_error;
    const report = console.__reportUncaught;
    delete console.__reportUncaught;
    globalThis.reportError = function reportError(e) {
        if (arguments.length === 0)
            throw new TypeError('reportError requires at least 1 argument');
        if (!fire(e)) report(e);
    };
})();
