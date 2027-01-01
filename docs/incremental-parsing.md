# Incremental parsing

An editor can keep one `Document` per open file. It holds the current text,
the first syntax error, if any, and parsed units such as function declarations.
An edit inside an independent unit can replace just that unit. An edit that
might change how the rest of the file parses goes through the file parser.

Enable `incremental` on the language crate. It is off by default. It adds
`lumen-common/incremental`, which uses `portable-text` and `alloc` and works
without `std`.
The JavaScript adapter also enables `compiler`. Enable `typed` for the
TypeScript adapter. The editor features work without enabling the JIT.

| Crate | Document module | Argument to `Document::new` |
| --- | --- | --- |
| `lumen-js` | `lumen_js::incremental` | `JavaScript::Script`, `JavaScript::Module` or `JavaScript::Jsx` |
| `lumen-js` with `typed` | `lumen_js::typescript::incremental` | `lumen_js::typescript::Lang::Ts` |
| `lumen-py` | `lumen_py::incremental` | `Python` |
| `lumen-luau` | `lumen_luau::incremental` | `Luau::Luau` or `Luau::Lua` |
| `lumen-gdscript` | `lumen_gdscript::incremental` | `GdScript` |
| `lumen-pascal` | `lumen_pascal::incremental` | `Pascal` |

## Editing a function

```rust
use lumen_js::incremental::{Document, JavaScript};

let src = "function f() { return 1; }\nfunction g() { return 2; }";
let mut doc = Document::new(JavaScript::Script, src);
assert!(doc.error().is_none());

let g = doc.units()[1].clone();
let at = src.find('1').unwrap();
let change = doc.edit(at..at + 1, "100").unwrap();
assert_eq!(change.reused, 1);
assert!(doc.error().is_none());

let current = &doc.units()[1];
assert!(g.same_tree(current));
assert_eq!(current.span().start, g.span().start + 2);
assert_eq!(&doc.text()[current.span()], "function g() { return 2; }");
```

When an editor supplies the entire new file, call `doc.update(new_text)`.
The document compares the shared prefix and suffix, respecting Unicode
boundaries. It can reuse the same trees as an explicit range edit when
only one function changed. An explicit edit avoids scanning unchanged text.

All ranges are half-open UTF-8 byte ranges in the **current** text. Apply
successive edits in order. A reversed range, an out-of-bounds endpoint or
a split UTF-8 character returns `InvalidEdit` and leaves the document intact.
Convert editor coordinates to bytes before editing. A Unicode scalar column
and an editor's UTF-16 column can differ.

A syntactically invalid edit still updates the text. Read `error()` after
every edit. While the document is invalid, `units()` is empty. Repairing the
same function can recover the previous siblings. If the edit moves elsewhere
during recovery, the document checks the entire file.

`Change::scope` distinguishes a no-op, a single unit and a file parse.
`reused` counts unchanged trees. `reparsed_bytes` is the size of the selected
syntax region. It excludes lookahead, abandoned local attempts and the
cost of updating the text. Replacing a range can move the suffix of the
source string. When the length changes, later units also get new spans.

## Boundaries and context

Only the language parser chooses a unit. The common document controls text
updates, range shifts, sharing, invalidation and recovery. Each frontend
checks that the new syntax consumes exactly the intended unit and preserves
the context needed by its neighbors.

- JavaScript uses eager top-level function and class declarations, including
  exports, async functions and generators. A single variable initialized
  with a function, arrow or class is eligible. The lexer checks the slash
  goal on both sides. A method edit reparses
  its class so private names, constructors and `super` are checked together.
  A decorated class can require a file parse. JSX modules inherit the
  file's pragmas. They reparse the file when edits change a generated
  import name or the runtime numbers templates across declarations.
- TypeScript supports named declarations, concrete class methods and
  single variable declarations of functions or arrows. A fragment keeps
  the function and class tables for its own syntax.
- Python includes top-level functions and direct methods of top-level
  classes. Each range includes decorators and indentation. A change to
  the numeric literal limit also invalidates reuse.
- Lua and Luau replay the visible outer bindings for a named declaration.
  Ambiguous environment assignments, jumps and type aliases can require
  a complete parse.
- GDScript checks top-level functions, indentation, annotations and statement
  boundaries. Warning regions and continuations can prevent local reuse.
- Pascal uses complete procedure and function implementations through their
  closing semicolon. Directives inside a routine can affect the rest of
  the file. The editor uses the parser without external include files.

In JavaScript and TypeScript, a variable declaration can omit the final
semicolon. To reparse locally, the editor then requires the end of the
file or a clear declaration head on a new line. For example, changing
`x => x + 1` to `x => x + 10` can reuse the next `const` declaration.
An ambiguous continuation, a comment at the boundary, or a change to the
lexical context can require a full parse.

For a nested edit the reusable enclosing function is the unit of work.
Some statements have no reusable unit. Always take spans from the current
document. Cloned units keep their original spans and share immutable syntax.
Drop old snapshots when they are no longer needed.

The editor API exposes syntax and declaration information. To run or compile
a revision, use the normal pipeline on `doc.text()`. Binding, type analysis,
lowering and code generation still have to account for dependencies across
the entire program.

## Checking changes

The [shared test suite](../tests/incremental/README.md) runs each edit
through both public update paths and checks them against a fresh parse.
It covers tree identity, syntax metadata, diagnostics and invalid ranges.
