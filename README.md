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

Links in the text are underlined in the accent colour: web and mail addresses
anywhere, in comments, strings or prose; the targets of Markdown's links and
HTML's `href` and `src`; words that are paths to files that are there, from the
file's folder, the project's or `~`, such as `docs/guide.md` or
`src/main.rs:12:5`; and the links a file's servers find, such as C's includes.
Ctrl+click, or Follow Link in the right-click menu, follows one: a file opens
in a tab, at the line given, if any, or the heading, as `#getting-started`
names "Getting Started" in Markdown, as GitHub has it, or an HTML element's
`id`, in that file or the same one; and anything else, such as a web page, a
folder or a PDF, in the app the system has for it. With Ctrl held, the link
under the pointer is coloured.

The header bar's back and forward buttons go back to where the cursor was
before going to a definition, following a link, going to a line, a match, a
reference or a problem from the sidebar, or opening or selecting another tab,
and forward again; both show while there is somewhere to go either way.
Alt+Left and Alt+Right, the mouse's side buttons and swiping two fingers across
the touchpad do the same, the swipe, as in Firefox, only where what is under
the fingers can scroll no further that way.

A file whose first line ends in CRLF is saved with CRLF on every line. In
regular expression replacements, `\0` stands for the whole match, `\1` for its
first group, and so on.

Shortcuts that no menu shows:

| Shortcut                          | Action                                |
| --------------------------------- | ------------------------------------- |
| F9                                | Show or hide the sidebar              |
| Ctrl+N                            | New file                              |
| Ctrl+W                            | Close tab                             |
| Ctrl+Q                            | Quit                                  |
| Ctrl+click                        | Follow link, or else go to definition |
| Alt+Left, Alt+Right               | Go back, forward                      |
| Ctrl+/                            | Comment or uncomment                  |
| Ctrl+G, Ctrl+Shift+G              | Next, previous match                  |
| Ctrl+C, Ctrl+X, with no selection | Copy, cut the line                    |
| Alt+Shift+Right, Alt+Shift+Left   | Grow, shrink the selection            |

## Languages

Craft highlights every language GtkSourceView knows. For those below, it runs
the language's servers, as [`src/config.toml`](src/config.toml) gives them
and the configuration may change: those after a semicolon beside the first,
and of a list such as "nixd or nil", the first found. The last column says
what a server runs itself, where it is installed.

| Language                          | Servers                                                 | Also runs         |
| --------------------------------- | ------------------------------------------------------- | ----------------- |
| Rust                              | rust-analyzer                                           | clippy, where set |
| C, C++, Objective-C, CUDA, OpenCL | clangd                                                  | clang-tidy        |
| Go                                | gopls                                                   |                   |
| Python                            | basedpyright, pyright, ty or pylsp; Ruff                |                   |
| JavaScript, TypeScript, JSX, TSX  | TypeScript 7's tsc, vtsls or typescript-language-server |                   |
| JSON                              | vscode-json-language-server                             |                   |
| CSS                               | vscode-css-language-server                              |                   |
| SCSS, Less                        | vscode-css-language-server                              |                   |
| HTML                              | vscode-html-language-server; SuperHTML                  |                   |
| Markdown                          | Marksman; rumdl                                         |                   |
| Shell                             | bash-language-server                                    | ShellCheck, shfmt |
| Ruby, ERB                         | ruby-lsp or Solargraph                                  | RuboCop           |
| Terraform                         | terraform-ls; TFLint                                    |                   |
| Nix                               | nixd or nil                                             |                   |
| Zig                               | zls                                                     |                   |
| Lua                               | lua-language-server                                     |                   |
| TOML                              | Taplo or Tombi                                          |                   |
| YAML                              | yaml-language-server                                    |                   |
| Java                              | Eclipse JDT LS                                          |                   |
| C#                                | OmniSharp or csharp-ls                                  |                   |
| Kotlin                            | kotlin-lsp or kotlin-language-server                    |                   |
| Swift                             | SourceKit-LSP                                           |                   |
| PHP                               | Phpactor or Intelephense                                |                   |
| Haskell, Literate Haskell         | haskell-language-server                                 |                   |
| OCaml, Reason                     | ocamllsp                                                |                   |
| Dart                              | the Dart SDK's                                          |                   |
| Dockerfile                        | docker-langserver                                       |                   |
| CMake                             | neocmakelsp or cmake-language-server                    |                   |
| Meson                             | mesonlsp                                                |                   |
| LaTeX, BibTeX                     | TexLab                                                  |                   |
| XML, XSLT, DTD, DocBook, Mallard  | LemMinX                                                 |                   |
| Vala                              | vala-language-server                                    |                   |
| Ada                               | ada_language_server                                     |                   |
| Astro                             | astro-ls                                                |                   |
| Makefile, Automake, M4            | autotools-language-server                               |                   |
| AWK                               | awk-language-server                                     |                   |
| Blueprint                         | blueprint-compiler                                      |                   |
| D                                 | serve-d                                                 |                   |
| Django templates                  | djlsp                                                   |                   |
| Elixir                            | Expert or ElixirLS                                      |                   |
| Erlang                            | ELP                                                     |                   |
| F#                                | FsAutoComplete                                          |                   |
| Fish                              | fish-lsp                                                |                   |
| Forth                             | forth-lsp                                               |                   |
| Fortran                           | fortls                                                  |                   |
| Graphviz                          | dot-language-server                                     |                   |
| GLSL                              | glsl_analyzer or glslls                                 |                   |
| Groovy, Gradle                    | groovy-language-server                                  |                   |
| Julia                             | LanguageServer.jl                                       |                   |
| Lean                              | Lake or Lean's                                          |                   |
| MATLAB                            | matlab-language-server                                  |                   |
| Pascal                            | pasls                                                   |                   |
| Perl                              | Perl Navigator                                          |                   |
| Prolog                            | SWI-Prolog's lsp_server                                 |                   |
| Protocol Buffers                  | protols or Buf                                          |                   |
| Puppet                            | puppet-languageserver                                   |                   |
| R                                 | the languageserver package                              |                   |
| reStructuredText                  | Esbonio                                                 |                   |
| RPM spec                          | rpm_lsp_server                                          |                   |
| Scala                             | Metals                                                  |                   |
| Solidity                          | the Nomic Foundation's, vscode-solidity-server or solc  |                   |
| SQL                               | sqls                                                    |                   |
| Standard ML                       | Millet                                                  |                   |
| Verilog, SystemVerilog            | Verible or svls                                         |                   |
| VHDL                              | vhdl_ls                                                 |                   |
| Tcl                               | tclsp                                                   |                   |
| Twig                              | Twiggy                                                  |                   |
| YARA                              | YARA-X or yls                                           |                   |

What a file's servers find wrong is underlined, whether they publish it or give
it on request, with their fixes among the code actions. Where underlines
overlap, the worst shows: an error over a warning, a warning over information,
and information over a hint, as each server says of what it finds.

What only one server can answer, such as completion, a description of what is
under the pointer, renaming or formatting, is asked of the first of a file's
servers that says it does it, in their order. So the later ones format files
that the first does not, as rumdl does Markdown and Ruff Python, while
SuperHTML only checks HTML, which the HTML server formats. Of Craft's own
choices, one not found is an error only if none of its language's servers is
found. rust-analyzer runs clippy where its settings say to, as `settings` in
the configuration shows.

Where a file's servers do so, the menu goes to a definition, or to that of a
type, finds references, but for the declaration, and implementations, every
one, listed in the find page until closed, renames, and formats the file, or
only what is selected. As the cursor rests on a name, its other uses in the
file are shaded, and growing the selection takes in the syntax around it, a
step at a time, which shrinking it undoes. What is typed in a name that the
server links to others, such as an HTML element's in its opening and closing
tags, is typed in them too. Moving or renaming a file or folder, from its
menu in the file tree, has the servers update what refers to it, such as
imports, where one running would and the dialog is left ticked to, leaving the
files they change unsaved, as does dragging it in the tree onto a folder, or a
file in one, or below the rows for the project's own folder, to move it there,
the folders opening as they are dragged over and the tree scrolling at its
edges.

## Configuration

Every setting, its default and what it does is in
[`src/config.toml`](src/config.toml). Craft reads `~/.config/craft/config.toml`
over it as it starts, or `config.toml` in `$XDG_CONFIG_HOME/craft` where that
is set. It is in four tables: `editor`, for how editors show and edit text;
`theme`, for how Craft looks; `languages`, for each language's servers,
indent and tokens; and `servers`, for each server's command, settings and
initialization options. A setting given replaces the default, but for a
table, where each thing given replaces that one alone, all the way down, the
rest staying as they are: a setting for a server leaves the others Craft gives
it. Only `theme.tokens` replaces the default whole. A setting Craft does not
know is an error. If the file cannot be read or used, Craft starts with the
defaults, and the first window says what is wrong with it, and where, as it
does of a setting that cannot be used, such as a language there is none of.

```toml
[editor]
line_numbers = true
margin = 100
indent = 4

[theme]
style = "dark"
scheme = { light = "kate", dark = "oblivion" }

[theme.syntax]
keyword = { color = { light = "#a51d2d", dark = "#f66151" }, bold = true }
comment = { italic = true }

[theme.colors.underlines]
warning = { light = "#c64600", dark = "#f8e45c" }

[languages]
# pylsp, then Ruff, which formats.
python.servers = ["pylsp", "ruff"]
# The first of these found.
c.servers = [["clangd", "ccls"]]
markdown.servers = []
makefile.indent = "tabs"
rust.tokens = { function = { color = { light = "#c64600", dark = "#ffa348" } } }

[servers]
clangd.command.arguments = ["--background-index"]
# TypeScript 7's preview server, by its own name.
tsc.command.executable = "tsgo"
rust-analyzer.settings.rust-analyzer.check.command = "clippy"
```

Languages are named by their LSP identifiers, as `languages` in
[`src/config.toml`](src/config.toml) names them, or by GtkSourceView's, such as
`python3` or `chdr` for C headers, which go before LSP's: servers, tokens or an
indent given for `chdr` are for C headers alone, those for `c` for C files and
headers. Where both have tokens, GtkSourceView's are over LSP's.

A language's `servers` are asked in their order, each a server's name or a list
of them, the first found on the project's `PATH` to be run, and `[]` runs none.
Languages given the same server share it. A server is named after its program,
which runs it with no arguments unless its `command` says otherwise: its
`executable`, a program by name or path, or a list of them, the first found on
the `PATH` to be run, and its `arguments`, a list. Either can be given alone,
the other staying as it is, so `tsc.command.executable = "tsgo"` runs tsgo with
the arguments Craft gives tsc. A server's `settings` are as its documentation
gives them, under the names of their sections. A server given and not found is
an error, as is a language's first by default where none of its servers is
found.

`theme.syntax` restyles the scheme, by GtkSourceView's names for kinds of
text: `keyword`, `string`, `comment` and the others every language has, a
language's own, such as `rust:attribute`, and the editor's, such as `text`,
`selection` or `current-line`. What a style leaves out, the scheme says. Craft
writes the scheme it makes of them to `craft/styles` in the user's runtime
folder.

Wrap Lines in the main menu turns wrapping on or off for a window, whatever
`editor.wrap_lines` says.

## Licence

Craft is under the GNU GPL, version 3 or later. Its file icons are GNOME
Builder's, Seti's, Simple Icons' and NixOS's, under the licences in
[`data/icons/COPYING`](data/icons/COPYING). To take Builder's newer icons, copy
the `-symbolic.svg` files in its `data/icons/hicolor/scalable/mimetypes` to
`data/icons/scalable/mimetypes`, and list new ones in
`data/icons/icons.gresource.xml`.
