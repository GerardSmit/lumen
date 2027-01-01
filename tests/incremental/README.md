# Incremental parser tests

The same [runner](runner.rs) exercises every language through the public
[editor API](../../docs/incremental-parsing.md). Each frontend has a small
Cargo integration test that supplies its parser mode and describes the
syntax exposed by a declaration.

Run one language in isolation, using a timeout command that accepts seconds.

```sh
timeout 900 cargo test --locked --profile fast -p lumen-js --no-default-features --features incremental,typed --test incremental -- --nocapture
```

Run all languages together from the workspace root with up to eight jobs.

```sh
timeout 1200 cargo test --locked --profile fast -j 8 --no-default-features --no-fail-fast \
    -p lumen-js -p lumen-py -p lumen-gdscript -p lumen-luau -p lumen-pascal \
    --features lumen-js/incremental,lumen-js/typed,lumen-py/incremental,lumen-gdscript/incremental,lumen-luau/incremental,lumen-pascal/incremental \
    --test incremental -- --test-threads=8 --nocapture
```

Use `incremental` alone for the other crates. The `typed` feature adds
TypeScript. Both Lua dialects use `lumen-luau`. Each test reads its data
at run time. Changes to JSON files require no Rust rebuild.

## Cases

Each language has five groups of tests.

| File | Focus |
| --- | --- |
| `edits.json` | Valid edits, local changes, reuse and no-ops |
| `boundaries.json` | Invalidation, errors, repairs and range checks |
| `sequences.json` | Composed edits that depend on the surrounding syntax |
| `statements.json` | Declarations, control flow, modifiers and nesting |
| `expressions.json` | Expressions, operators, literal forms and precedence |

Each file is a nonempty JSON array. Use unique, descriptive names within
a file. Store literal source as a JSON string, escaping newlines, quotes
and backslashes. Each case starts with a new document.

| Case key | Meaning |
| --- | --- |
| `name` | Required, nonempty string |
| `source` | Required, initial program |
| `covers` | Feature labels exercised by the edits, required for statements and expressions. See the coverage inventory below. |
| `mode` | Optional. JavaScript uses `script` by default, `module` or `jsx` (JSX module). TypeScript uses `ts` by default or `jsdoc`. Omit for the other languages. |
| `initial` | `ok` by default, or `error` if starting with invalid code |
| `units` | Optional array of initial unit names in source order |
| `steps` | Required nonempty array. Each step applies to the result of the previous step. |
| `nest` | Optional templates for the 64 ordered three-level combinations of `if`, `else`, `for` and `while`. |

For a nested case, put one `$body` marker on its own indented line in
`source` and in each of the four wrappers. The runner inserts the innermost
`statement` and preserves indentation. Use `$depth` for a loop variable
that must be distinct at each level. All 64 programs run the same steps
and systematic edits. Failure names include the outer-to-inner path.

| Step key | Meaning |
| --- | --- |
| `find` | A nonempty literal substring of the current text. It must occur exactly once unless `occurrence` is given. |
| `occurrence` | Optional one-based occurrence of `find`, counting non-overlapping matches |
| `start`, `end` | Use these **instead of** `find` for an explicit half-open UTF-8 byte range. Use equal offsets to insert. |
| `replace` | Required literal replacement string. Use the empty string to delete. |
| `status` | Required. `ok` for accepted source, `error` for a syntax error, `invalid` for an invalid explicit byte range |
| `scope` | Optional expected range-edit result. Use `unit` for local reuse, `file` for a full parse, `unchanged` for a no-op. If absent, the runner verifies all consistency rules without requiring a particular strategy. |
| `snapshot_scope` | Optional expected whole-text update result. Defaults to `scope`. Can differ for ambiguous diffs. |
| `target` | Optional name of the one changed unit. Requires both paths to reparse that unit. |
| `reused` | Optional exact count of retained units for both paths |
| `units` | Optional complete array of unit names after this step |

For `invalid` use only `start`, `end`, `replace` and `status`. The runner
requires rejection with no change to the text, error or published trees.
For `error` both public views must expose the same error as parsing the
resulting file from scratch and must hide their units. Recovery may reuse
trees from the previous valid revision. A valid no-op must preserve
identity. A successful local change must replace exactly one tree, preserve
its siblings and select exactly the bytes in the updated unit.

Use `scope` assertions for edits whose behavior matters. A suite that only
compares diagnostics would allow an implementation to reparse every file.
Names, spans, selected metadata and syntax diagnostics are always checked
against a fresh document. These checks cover syntax, without executing the
programs or assuming compilation or type analysis is incremental.

Keep cases independent, language-specific and small. Avoid generated
expectations copied from the incremental parser. The file names and
one-based step numbers in failures refer to the current revision.

## Systematic edits

The `::sweep` tests take the source of every case in all five groups, including
the parser mode, and visit every byte offset through EOF. Inside a UTF-8
scalar an insertion or a replacement starting or ending there must be
rejected. Reversed and out-of-bounds ranges are also checked. At a valid
boundary the runner tries inserting a
space, newline, identifier letter, quote, opening parenthesis, closing
brace, semicolon, slash and a four-byte letter. It also deletes and
replaces each scalar. It undoes each change on the same document. Both
edit paths are checked against a fresh parse after the edit and the undo.
The alphabet is finite and deterministic. Add a handwritten sequence to
test a particular grammar interaction or require a specific reuse strategy.

Pass `-- ::sweep --nocapture` after the Cargo target to run just these
tests. Pass `-- --skip ::sweep` for the handwritten cases alone.

## Coverage inventory

Run `python3 tests/incremental/coverage.py` at the workspace root. The
inventory reads each grammar's Rust syntax enums and checks that every
variant is tied to a case or has a specific reason it cannot occur in
that dialect's editor. It also checks for nested branches, loops and
language-specific syntax that has no separate node. Add labels such as
`Stmt::If` or `if.in-loop` to `covers` only when a case exercises them.
Use `--csv PATH` to list the cases behind each feature.

The inventory describes intended coverage. Run the Rust tests to verify
the actual results. Neither the inventory nor a finite set of edits can
prove correctness for every program or every sequence of edits.
