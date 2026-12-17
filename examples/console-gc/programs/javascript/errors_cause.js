const inner = new Error('inner');
const outer = new Error('outer', { cause: inner });
console.log(outer.message, outer.cause === inner, outer.cause.message);
class ValidationError extends Error {
  constructor(field, options) { super('invalid ' + field, options); this.name = 'ValidationError'; this.field = field; }
}
try { throw new ValidationError('age', { cause: 'too low' }); } catch (e) { console.log(e.name, e.message, e.field, e.cause, String(e)); }
function order() {
  const out = [];
  try { out.push('try'); throw new RangeError('r'); }
  catch (e) { out.push('catch ' + e.name); return out.concat('return'); }
  finally { out.push('finally'); }
}
console.log(order().join(','));
function finallyWins() { try { return 'a'; } finally { return 'b'; } }
console.log(finallyWins());
try { null.x; } catch (e) { console.log(e instanceof TypeError, e.constructor.name); }
try { undefinedName; } catch (e) { console.log(e instanceof ReferenceError, e.name); }
try { new Array(-1); } catch (e) { console.log(e instanceof RangeError); }
try { JSON.parse('{bad'); } catch (e) { console.log(e instanceof SyntaxError); }
const agg = new AggregateError([new Error('a'), new Error('b')], 'many');
console.log(agg.errors.length, agg.message, agg.name, agg instanceof Error);
Promise.reject(new Error('async fail')).catch((e) => console.log('caught', e.message)).finally(() => console.log('cleanup'));
try { throw { code: 42 }; } catch ({ code }) { console.log(code); }
try { try { throw new Error('first'); } finally { console.log('inner finally'); } } catch (e) { console.log(e.message); }
console.log(Object.prototype.toString.call(new Error('x')), typeof Error.prototype.toString);
