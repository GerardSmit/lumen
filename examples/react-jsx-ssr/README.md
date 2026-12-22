# React JSX / TSX SSR on lumen

Server-side render React components with `react-dom/server`'s `renderToString`.

## `.jsx` and `.tsx` run directly

lumen's parser reads JSX and TypeScript syntax itself, so no build tool is needed:

```sh
npm install
../../target/release/lumen-cli app.jsx
```

```
<div><h1>hello</h1><h1>world 🌏</h1></div>
```

```sh
../../target/release/lumen-cli app.tsx
```

`app.tsx` (a recursive component with `interface` and `React.FC<…>` annotations) renders a nested
tree and reports its SSR time. Types are stripped, not checked.

## Through esbuild

`render.mjs` is the other route: it transpiles a file with esbuild's `tsx` loader (which itself
runs on lumen), writes `_app.mjs` and imports it.

```sh
../../target/release/lumen-cli render.mjs app.tsx
```

`render.mjs` sets `ESBUILD_WORKER_THREADS=0`, so esbuild uses its subprocess service.

## How it works

- **JSX.** The runtime is `automatic` by default (the elements import from `react/jsx-runtime`).
  A `tsconfig.json` or a file pragma (`@jsxRuntime`, `@jsxImportSource`, `@jsx`, `@jsxFrag`) can
  change that. The transform is in the engine's parser (`crates/lumen-js/src/parser/jsx.rs`).
- **Module resolution.** `import React` and `import { renderToString }` stay ESM imports; lumen
  resolves them from `node_modules` and follows `react-dom/server`'s CommonJS re-export chain
  (`server.js → server.node.js → cjs/*.js`) to expose `renderToString` as a named ESM export.

For a pure-`React.createElement`, no-transpile version served over `node:http`, see
`examples/react-ssr`.
