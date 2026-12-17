class AppError extends Error {
  constructor(message, code) {
    super(message);
    this.code = code;
  }
}

class NotFound extends AppError {
  constructor(what) { super(what + ' not found', 404); this.what = what; }
}

const order = [];
function risky(n) {
  try {
    order.push('try' + n);
    if (n === 1) throw new NotFound('user');
    if (n === 2) throw new TypeError('bad type');
    if (n === 3) return 'returned';
    return 'plain';
  } catch (e) {
    order.push('catch:' + e.message);
    if (e instanceof AppError) return 'app:' + e.code;
    throw e;
  } finally {
    order.push('finally' + n);
  }
}

for (const n of [0, 1, 3]) console.log(risky(n));
try {
  risky(2);
} catch (e) {
  console.log(e instanceof TypeError, e instanceof Error, e instanceof AppError, e.message);
}
console.log(order.join(' '));

function nested() {
  try {
    try {
      throw new Error('inner');
    } finally {
      order.push('inner-finally');
    }
  } catch (e) {
    return e.message + '!';
  }
}
console.log(nested(), order[order.length - 1]);

function finallyOverrides() {
  try { return 'try'; } finally { order.push('f'); }
}
console.log(finallyOverrides());

try {
  null.prop;
} catch (e) {
  console.log(e instanceof TypeError);
}
try {
  undefinedVariable + 1;
} catch (e) {
  console.log(e instanceof ReferenceError);
}
const err = new NotFound('page');
console.log(err.name === 'Error', err.what, err.code, String(err.message));
