# Ruster for VS Code

Colours, a Run button and error checking for programs in the Ruster language (`.rus` files).

## Install

1. Download the file `ruster-0.1.0.vsix`.
2. In VS Code press `Ctrl+Shift+P`, type `Install from VSIX` and choose **Extensions: Install from VSIX...**
3. Pick the downloaded file. Then open a `.rus` file.

The extension needs the compiler, `ruster.exe`. The easiest way is to open the folder with your programs
(**File > Open Folder...**) and have `ruster.exe` in it, or in a folder `windows` inside it. If it is somewhere else, the
extension tells you that it did not find it: press **Choose ruster.exe** and pick the file. You do that only once.

## What it does

- **Run**: the play button at the top right, or `Ctrl+F5`. It saves the file and runs it in the terminal, where you can
  also type if your program reads input. Running again stops the old run first.
- **Build**: the small arrow next to the play button, then **Build**. It writes the `.exe` next to your program.
- **Errors**: when you open or save a file, mistakes get a red underline. Hold the mouse over it to read what is wrong, or
  open the list with `Ctrl+Shift+M`. With `use autofix`, the words that the compiler corrected get a blue underline.
- **Files without a `main`**: if `game.rus` says `use helpers`, then Run, Build and the error check in `helpers.rus` work
  on `game.rus`.
- **Snippets**: type a word and press `Tab` or `Enter`: `main`, `fn`, `struct`, `enum`, `if`, `ifelse`, `while`, `for`,
  `forrange`, `match`, `matchok` (for `T!`), `matchsome` (for `T?`), `window` (a whole window program), `spawn` (a thread
  with a channel).
- The `Tab` key writes 4 spaces, because Ruster does not allow tabs. `Ctrl+/` turns lines into comments and back.

## If something does not work

- **"... is too old to look for errors while you write"**: your `ruster.exe` does not know the command `check` yet. Get a
  newer one. Run and Build work with the old one too.
- **"its folder must be open in VS Code"**: you opened only the file, for example with a double click. Press **Open Folder**.
- **"This folder is in Restricted Mode"**: VS Code does not trust a folder until you say so. Press **Manage Workspace
  Trust** and then **Trust**, once for each folder. Until then programs are not run, and a compiler inside the folder is
  not used.
- **"The terminal process ... failed to launch (exit code: 1)"**: that is how VS Code says that a program ended early with
  an error. The lines above it say what was wrong.
- **To choose another compiler**: open the settings with `Ctrl+,` and search for `ruster.path`.
