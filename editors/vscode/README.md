# Nova for VS Code

Language support for the Nova programming language: syntax
highlighting, snippets and editor configuration. Runs in VS Code and any
VS Code-compatible editor (VSCodium, Cursor, Windsurf, ...).

## Features

### Syntax highlighting

The TextMate grammar (`source.nova`) is derived from the real lexer
(`src/lexer.rs`), not guessed from documentation:

- Comments: `// line` and `/* block */` (non-nested, may span lines).
- Keywords: `let fn if else elif while loop for in return break continue
  match import throw try catch struct`, word operators `and or not`.
- Constants: `true`, `false`, `nil`; the `_` match wildcard.
- Numbers: integers, floats and exponents (`42`, `3.14`, `1e3`, `2.5E-2`).
- Strings: double-quoted with escapes (`\n \t \r \\ \" \0 \' \{ \}`) and
  `f"..."` interpolated strings where `{ expression }` is highlighted as
  embedded Nova code (nested strings and braces included).
- Operators: arithmetic, comparison, logical, bitwise (`& | ^ ~ << >>`),
  range (`..`, `..=`), assignment and compound assignment, `=>`, `?`.
- Names: function names after `fn`, type names after `struct`, struct
  constructor calls (`Point(...)`), field access (`p.x`), builtin calls
  (`split`, `json_parse`, ...) and VM-native calls (`print`, `len`, ...).
- Punctuation: parentheses, braces, brackets, separators.

### Snippets

| Prefix | Expands to |
|---|---|
| `fn` | Named function declaration |
| `struct` | Struct (record) declaration |
| `if` | If block |
| `elif` | Elif branch |
| `for` | For-in loop |
| `match` | Match expression with wildcard arm |
| `try` | Try/catch block |
| `import` | Module import |
| `closure` | Closure bound to a local |
| `maplit` | Map literal |

### Editor configuration

Line/block comments, bracket matching, auto-closing and surrounding pairs,
a Nova-aware word pattern (identifiers and numbers) and brace-based
indentation rules.

## Install

### Development host (F5)

1. Open the `editors/vscode` folder in VS Code.
2. Press `F5` - an Extension Development Host window opens with the
   extension loaded.
3. Open any `.nova` file in that window.

### Package as a `.vsix`

```powershell
npm install -g @vscode/vsce   # once
cd editors/vscode
vsce package                 # produces nova-lang-0.6.0.vsix
code --install-extension nova-lang-0.6.0.vsix
```

`npx @vscode/vsce package` works too if you do not want a global install.
The `publisher` field in `package.json` is a placeholder - set it to your
Marketplace publisher id before `vsce publish`.

## Builtin highlighting maintenance

The builtin call list is a fixed alternation generated from
`nova doc --json`, embedded in the grammar so highlighting needs no runtime
dependency. After adding or removing a builtin:

```powershell
# from editors/vscode - verify the grammar matches the catalog
powershell -File scripts/check-builtins.ps1 -NovaExe ..\..\target\release\nova.exe

# rewrite the alternation from the catalog
powershell -File scripts/check-builtins.ps1 -NovaExe ..\..\target\release\nova.exe -Update
```

`-NovaExe` may be omitted when `nova` is on `PATH` (or `NOVA_EXE` is set).
The script exits 0 only when the grammar and catalog name sets are identical.

## Layout

```
editors/vscode/
|-- package.json                  extension manifest (language, grammar, snippets)
|-- language-configuration.json   brackets, comments, auto-close, indentation
|-- syntaxes/nova.tmLanguage.json TextMate grammar for source.nova
|-- snippets/nova.json           snippet pack
|-- scripts/check-builtins.ps1    builtin alternation <-> nova doc --json check
`-- README.md
```

## Requirements and limits

- VS Code 1.75 or newer.
- Highlighting and snippets only: the Nova language server (`nova lsp`) is
  not wired into this extension, so there are no semantic features
  (completion, hover, diagnostics) yet.
- The builtin list is a snapshot of `nova doc --json`; run the check script
  whenever the standard library changes.
