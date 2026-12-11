# Craft

A code editor for GNOME, written in Rust with GTK 4, libadwaita,
GtkSourceView and libspelling.

## Building

You need Rust 1.92 or newer, and GTK 4.14, libadwaita 1.7, GtkSourceView 5.12
and libspelling 0.1 or newer, with their development files:

| Distribution  | Packages                                                                 |
| ------------- | ------------------------------------------------------------------------ |
| Fedora        | `gtk4-devel libadwaita-devel gtksourceview5-devel libspelling-devel`     |
| Debian/Ubuntu | `libgtk-4-dev libadwaita-1-dev libgtksourceview-5-dev libspelling-1-dev` |
| Arch          | `gtk4 libadwaita gtksourceview5 libspelling`                             |

Then `cargo install --path .` installs it to `~/.cargo/bin`. To launch it from
the desktop too, with its icon, as long as `~/.cargo/bin` is on the desktop's
`PATH`:

```sh
install -Dm644 data/io.github.clayts.Craft.desktop -t ~/.local/share/applications
install -Dm644 data/icons/scalable/apps/io.github.clayts.Craft.svg -t ~/.local/share/icons/hicolor/scalable/apps
install -Dm644 data/icons/symbolic/apps/io.github.clayts.Craft-symbolic.svg -t ~/.local/share/icons/hicolor/symbolic/apps
update-desktop-database ~/.local/share/applications
```

The last, from desktop-file-utils, lets the desktop offer Craft for the kinds
of file it edits: plain text, and the common kinds of code, markup and
configuration as kinds of their own, with empty files.

With Nix, `nix run` runs it, `nix build` builds it into `./result`, with its
launcher and icons, and `nix develop` gives a shell for working on it, with
language servers for its files.

## Usage

```sh
craft [FOLDER | FILE]...
```

Each folder opens as a project in a window of its own, and files as tabs in the
last folder's window, or else in a new one.

Language servers are found on the `PATH`, as direnv sets it for the project if
it has an `.envrc`, so they can come from its development shell. Spell checking
uses the dictionaries Enchant finds, such as Hunspell's. Launch Terminal opens
`xdg-terminal-exec`, if it is installed, or else the first common terminal
found.

The sidebar's Git page runs `git` in the project's work tree: it switches and
creates branches, and from a branch's menu in the list, merges it into the
branch checked out, the branch here for a remote's that one tracks, or deletes
it, once confirmed, here and its remote's, on the remote too, as `git branch -d`
does, so neither unless merged into the branch checked out; fetches, pruning
branches gone from the remote, pulls and pushes, a branch without an upstream to
the remote, `origin` or else the first; stashes changes, and applies, pops or
drops the stash; shows how a file has changed since the commit checked out, in a
tab, as it is clicked, each hunk under the number of the line it starts at, with
buttons in the gutter by each hunk, and by each line changed as the pointer is
over it, to stage it, or unstage it if it is staged, to discard it, and to go to
it in its file, except in a file in conflict, binary, a link or a submodule; has
buttons beside each file, to stage it, or unstage it, to discard its changes,
unstaging any that are staged first, and to open it; discards every change,
resetting the files git tracks to the commit checked out, moving files git does
not track to the trash; and commits, with a subject and a description asked for
in a dialog, kept if it is cancelled, those staged, or if none are, every
change, or a merge under way, only those staged, with its message as git
suggests it; the buttons to commit and to discard every change show only while
something has changed or a merge is under way. A button to discard turns red as
it is clicked, and discards only if clicked again before the pointer leaves it.
The page's button counts the files that have changed. Git does not ask for
passwords, as there is no terminal to ask in, so pushing and pulling need a
credential helper or SSH keys.

Images, such as PNG, JPEG and SVG files, open as pictures to look at, scaled
down to fit the tab, and shown anew as they change on disk. An SVG file opens as
text where GTK cannot draw SVG.

A file whose first line ends in CRLF is saved with CRLF on every line. In
regular expression replacements, `\0` stands for the whole match, `\1` for its
first group, and so on.

Shortcuts that no menu shows:

| Shortcut                          | Action                   |
| --------------------------------- | ------------------------ |
| F9                                | Show or hide the sidebar |
| Ctrl+N                            | New file                 |
| Ctrl+W                            | Close tab                |
| Ctrl+Q                            | Quit                     |
| Ctrl+click                        | Go to definition         |
| Ctrl+E                            | Find references          |
| Ctrl+R                            | Rename symbol            |
| Ctrl+/                            | Comment or uncomment     |
| Ctrl+G, Ctrl+Shift+G              | Next, previous match     |
| Ctrl+C, Ctrl+X, with no selection | Copy, cut the line       |

## Languages

Craft highlights every language GtkSourceView knows. For those below, it runs
the language's server, the first of those listed that it finds, and beside it
the language's linters, where they are found. Each language's identifier, by
which the configuration names it, is in [`src/lsp/mod.rs`](src/lsp/mod.rs).

| Language                          | Server                                                  | Linters                           |
| --------------------------------- | ------------------------------------------------------- | --------------------------------- |
| Rust                              | rust-analyzer                                           | clippy, run by the server, if set |
| C, C++, Objective-C, CUDA, OpenCL | clangd                                                  | clang-tidy, run by the server     |
| Go                                | gopls                                                   |                                   |
| Python                            | basedpyright, pyright, ty or pylsp                      | Ruff                              |
| JavaScript, TypeScript, JSX, TSX  | TypeScript 7's tsc, vtsls or typescript-language-server |                                   |
| JSON                              | vscode-json-language-server                             | Biome                             |
| CSS                               | vscode-css-language-server                              | Biome                             |
| SCSS, Less                        | vscode-css-language-server                              |                                   |
| HTML                              | vscode-html-language-server                             | SuperHTML                         |
| Markdown                          | Marksman                                                | rumdl                             |
| Shell                             | bash-language-server                                    | ShellCheck, run by the server     |
| Ruby, ERB                         | ruby-lsp or Solargraph                                  | RuboCop, run by ruby-lsp          |
| Terraform                         | terraform-ls                                            | TFLint                            |
| Nix                               | nixd or nil                                             |                                   |
| Zig                               | zls                                                     |                                   |
| Lua                               | lua-language-server                                     |                                   |
| TOML                              | Taplo or Tombi                                          |                                   |
| YAML                              | yaml-language-server                                    |                                   |
| Java                              | Eclipse JDT LS                                          |                                   |
| C#                                | OmniSharp or csharp-ls                                  |                                   |
| Kotlin                            | kotlin-lsp or kotlin-language-server                    |                                   |
| Swift                             | SourceKit-LSP                                           |                                   |
| PHP                               | Phpactor or Intelephense                                |                                   |
| Haskell, Literate Haskell         | haskell-language-server                                 |                                   |
| OCaml, Reason                     | ocamllsp                                                |                                   |
| Dart                              | the Dart SDK's                                          |                                   |
| Dockerfile                        | docker-langserver                                       |                                   |
| CMake                             | neocmakelsp or cmake-language-server                    |                                   |
| Meson                             | mesonlsp                                                |                                   |
| LaTeX, BibTeX                     | TexLab                                                  |                                   |
| XML, XSLT, DTD, DocBook, Mallard  | LemMinX                                                 |                                   |
| Vala                              | vala-language-server                                    |                                   |
| Ada                               | ada_language_server                                     |                                   |
| Astro                             | astro-ls                                                |                                   |
| Makefile, Automake, M4            | autotools-language-server                               |                                   |
| AWK                               | awk-language-server                                     |                                   |
| Blueprint                         | blueprint-compiler                                      |                                   |
| D                                 | serve-d                                                 |                                   |
| Django templates                  | djlsp                                                   |                                   |
| Elixir                            | Expert or ElixirLS                                      |                                   |
| Erlang                            | ELP                                                     |                                   |
| F#                                | FsAutoComplete                                          |                                   |
| Fish                              | fish-lsp                                                |                                   |
| Forth                             | forth-lsp                                               |                                   |
| Fortran                           | fortls                                                  |                                   |
| Graphviz                          | dot-language-server                                     |                                   |
| GLSL                              | glsl_analyzer or glslls                                 |                                   |
| Groovy, Gradle                    | groovy-language-server                                  |                                   |
| Julia                             | LanguageServer.jl                                       |                                   |
| Lean                              | Lake or Lean's                                          |                                   |
| MATLAB                            | matlab-language-server                                  |                                   |
| Pascal                            | pasls                                                   |                                   |
| Perl                              | Perl Navigator                                          |                                   |
| Prolog                            | SWI-Prolog's lsp_server                                 |                                   |
| Protocol Buffers                  | protols or Buf                                          |                                   |
| Puppet                            | puppet-languageserver                                   |                                   |
| R                                 | the languageserver package                              |                                   |
| reStructuredText                  | Esbonio                                                 |                                   |
| RPM spec                          | rpm_lsp_server                                          |                                   |
| Scala                             | Metals                                                  |                                   |
| Solidity                          | the Nomic Foundation's, vscode-solidity-server or solc  |                                   |
| SQL                               | sqls                                                    |                                   |
| Standard ML                       | Millet                                                  |                                   |
| Verilog, SystemVerilog            | Verible or svls                                         |                                   |
| VHDL                              | vhdl_ls                                                 |                                   |
| Tcl                               | tclsp                                                   |                                   |
| Twig                              | Twiggy                                                  |                                   |
| YARA                              | YARA-X or yls                                           |                                   |

What a file's servers find wrong is underlined, whether they publish it or give
it on request, with their fixes among the code actions. Where underlines
overlap, the worst shows: an error over a warning, a warning over information,
and information over a hint, as each server says of what it finds.

What only one server can answer, such as completion, a description of what is
under the pointer, renaming or formatting, is asked of the first of a file's
servers that says it does it: the language's server, then its linters. So
linters format files that the language's server does not, as rumdl does
Markdown, Ruff Python, Biome JSON and CSS, and SuperHTML HTML. A linter not
found is no error. Linters run by a server are run where they are installed,
and clippy where rust-analyzer's settings say to, as `settings` below shows.

## Configuration

Craft reads `~/.config/craft/config.json` as it starts, or `config.json` in
`$XDG_CONFIG_HOME/craft` where that is set. Every setting is optional, and a
setting Craft does not know is an error. If the file cannot be read or used,
Craft starts with none of it, and what is wrong with it shows among the
problems in the sidebar of the first window, as does a setting that cannot be
used, such as a language there is none of:

```json
{
  "dark": true,
  "scheme": "solarized-light",
  "grid": true,
  "wrap_lines": true,
  "line_numbers": true,
  "cursor_position": false,
  "margin": 100,
  "format_on_save": false,
  "signature_help": false,
  "indent": 4,
  "indents": { "makefile": "tabs", "yaml": 2 },
  "servers": {
    "python": ["pylsp"],
    "c": ["clangd", "--background-index"],
    "markdown": null
  },
  "linters": {
    "python": [["ruff", "server"], ["pylint-ls"]],
    "typescript": []
  },
  "settings": {
    "rust-analyzer": { "rust-analyzer": { "cargo": { "features": "all" } } }
  },
  "theme": {
    "function, method": { "light": "#1c71d8", "dark": "#62a0ea" },
    "*.mutable": { "underline": true }
  },
  "themes": {
    "rust": { "function": { "light": "#c64600", "dark": "#ffa348" } },
    "chdr": { "*.declaration": { "bold": true } }
  },
  "underlines": {
    "error": "#e01b24",
    "warning": { "light": "#c64600", "dark": "#f8e45c" }
  },
  "colors": {
    "diff_added": { "light": "#26a269", "dark": "#8ff0a4" },
    "hover": "rgba(0, 0, 0, 0.1)"
  }
}
```

- `dark` makes Craft dark, or with `false`, light, whatever the system's style.
- `scheme` names the colour scheme that text is shown in, by its GtkSourceView
  identifier, such as `Adwaita`, `classic`, `cobalt`, `kate`, `oblivion`,
  `solarized-light` or `tango`, or of one added to
  `~/.local/share/gtksourceview-5/styles`. A scheme with light and dark
  variants shows whichever suits the style, as `Adwaita`, the default, does.
  Otherwise `{ "light": "kate", "dark": "oblivion" }` names one for each
  style, and a scheme left out is the default.
- `grid` shows the text over a grid, as on squared paper.
- `wrap_lines`, off unless `true`, has windows open with long lines wrapped.
  Wrap Lines in the main menu turns wrapping on or off for a window.
- `line_numbers`, off unless `true`, numbers editors' lines in a gutter.
- `cursor_position`, on unless `false`, shows the cursor's line and character,
  faintly, in an editor's bottom right corner as the cursor moves, for a moment.
- `margin` marks how many characters wide text should be, up to 1000, with a
  line down editors' text where it ends, and the text beyond shaded, in the
  scheme's colours. Without it, nothing is marked.
- `format_on_save`, on unless `false`, has the first of a file's servers that
  formats, format it as it is saved.
- `signature_help`, on unless `false`, shows what a call takes as you type its
  arguments.
- `indent` is how the Tab key indents, and how servers are asked to format:
  `"tabs"`, the default, for tabs, shown four columns wide, or a number of
  spaces. Servers that read their own configuration, such as Ruff, Biome,
  rustfmt or gofmt, format as it says instead.
- `indents` gives languages, by their identifiers or GtkSourceView's, an
  `indent` of their own.
- `servers` gives a language, by its identifier or GtkSourceView's, the command
  line of its server, or `null` for none. Languages given the same command line
  share a server.
- `linters` gives a language, by its identifier or GtkSourceView's, the command
  lines of its linters, in place of Craft's, or `[]` for none. Languages given
  the same command line share a linter.
- `settings` gives a server, by its program's name, the settings its
  documentation describes: for rust-analyzer to check with clippy,
  `{ "rust-analyzer": { "check": { "command": "clippy" } } }`.
- `theme` styles what servers pick out, in place of
  [`src/theme.json`](src/theme.json). A selector is a token type, or `*` for
  any, then any modifiers, each after a dot; several, separated by commas,
  share a style. A style can set `light` and `dark` colours, `bold`, `italic`,
  `underline` and `strikethrough`, each from the most specific rule that sets
  it, and of equally specific ones, the last.
- `themes` gives a language, by its identifier or GtkSourceView's, a theme of
  its own, which sets what it sets over the general one. Where both
  identifiers have themes, as `c` and `chdr` do for C headers, GtkSourceView's
  is over the other.
- `underlines` gives the colours that underline what servers find wrong: an
  `error`, `warning`, `information` or `hint`. Each is a colour, as CSS writes
  it, or `light` and `dark` ones, either of which may be left out. Errors and
  warnings otherwise take their colours from the scheme's own, if it has any.
  Problems' icons and the count of errors take the same colours.
- `colors` gives Craft's own colours, those that Adwaita does not, each as a
  colour, as CSS writes it, or `light` and `dark` ones, either of which may be
  left out, in place of Craft's:
  - `diff_added` and `diff_removed`, the text of lines added and removed in a
    diff, green and red, and `diff_added_background` and
    `diff_removed_background`, behind them, faintly green and red;
  - `diff_hunk`, the text of hunks' headers in a diff, grey, and `diff_rule`,
    the rule after each, faintly the text's colour;
  - `hover`, the tint over hovers and the completion popup, a quarter of their
    text's colour;
  - `search_selection`, behind the selected match in an editor being searched,
    faintly the accent colour;
  - `cursor_position`, the cursor's line and character in an editor's corner,
    faintly the text's colour, and `cursor_position_background`, behind it,
    mostly the editor's own;
  - `changed_stripes`, the stripes across the banner saying that a file has
    changed, faintly black;
  - `error_count`, the count of errors on the colour of errors, black or
    white, whichever shows the more clearly.

## Licence

Craft is under the GNU GPL, version 3 or later. Its file icons are GNOME
Builder's, Seti's, Simple Icons' and NixOS's, under the licences in
[`data/icons/COPYING`](data/icons/COPYING). To take Builder's newer icons, copy
the `-symbolic.svg` files in its `data/icons/hicolor/scalable/mimetypes` to
`data/icons/scalable/mimetypes`, and list new ones in
`data/icons/icons.gresource.xml`.
