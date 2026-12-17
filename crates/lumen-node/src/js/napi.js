// The raw namespace was captured by preamble.js before it removed the global.
function dlopen(module, filename) {
  module.exports = __node.loadNativeAddon(filename);
  return module.exports;
}
if (typeof process === "object" && process !== null) process.dlopen = dlopen;
Module._extensions[".node"] = function (module, filename) {
  dlopen(module, filename);
};
