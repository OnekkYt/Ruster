# Example programs

Open them, run them, change them. Every program is one file, with comments that explain the interesting places.

| Program | What it is |
|---|---|
| `notes.rus` | Notes: a list, a text box, search, Ctrl+S. Every note is a text file. |
| `todo.rus` | Tasks you can mark as done, with a filter. Saved by itself in `todo.txt`. |
| `paint.rus` | Drawing with the mouse: colours, brush sizes, undo, save and open. |
| `snake.rus` | The game, with the arrow keys. Every apple makes it faster. The best score is kept in `snake-best.txt`. |
| `pictures.rus` | A picture viewer: open one, then the arrow keys go through its folder. |
| `calculator.rus` | A calculator with buttons, keyboard, brackets and a paper roll. |
| `plot.rus` | Draws sin, cos and a formula of yours with axes. Click to zoom. |
| `clock.rus` | A stopwatch and a countdown with big digits. |
| `guess.rus` | Guess the number (console). |
| `word_count.rus` | Counts the lines, words and characters of a file (console). |
| `download_sim.rus` | Three pretended downloads at the same time, with threads (console). |

## Running them on Windows

Open PowerShell in the folder that has `ruster.exe` and this `examples` folder. Then:

```
.\ruster.exe run examples\notes.rus
.\ruster.exe run examples\guess.rus
.\ruster.exe run examples\word_count.rus -- examples\README.md
```

What stands after `--` goes to the program. To get a program you can double-click or give to a friend:

```
.\ruster.exe build examples\snake.rus -o snake.exe
```

The programs save their files in the folder you start them from. The notes go into a folder `notes` if there is one
(make it with `mkdir notes`).

If you made a mistake, `ruster.exe` says where it is: `examples\snake.rus:27:5: error: ...` means line 27, column 5.

On Linux: `./ruster run examples/notes.rus`. The window programs need GTK 3.

## Try changing this

**`snake.rus`**

1. Make the game faster or slower: change the numbers in `step_time`. 150 is the start, 4 is how much faster it gets with
   every apple, 60 is the fastest.
2. Make the board bigger: change `columns` and `rows`.
3. Let the snake go through the walls and come out on the other side: in `step`, take away the three lines from
   `if head.x < 0 ...` to `return`, and calculate the head like this:
   `x: (g.snake[0].x + g.direction.x + columns()) % columns()`, and the same for `y` with `rows()`.

**`paint.rus`**

1. Add a colour: one more line in `colours`, for example `Colour(name: "Pink", r: 240, g: 120, b: 180),`. Put it at the
   end, because saved drawings remember the number of a colour.
2. Add a bigger brush: a number in `sizes`, and a name in the list of the `Brush` drop-down.
3. Put a button "Redo" next to "Undo". Hint: keep the strokes that undo takes away in a second list.

**`plot.rus`**

1. Draw another formula: change what `wave` returns, for example to `math.sqrt(x)` or `math.tan(x)`, and its name in `curves`.
2. Add a fourth curve: one more `Curve(...)` line in `curves`.

**`calculator.rus`**

1. Add a button for `%` and let it calculate: `50%` is `50 / 100`. Hint: look at the end of `number`.
2. Let the paper roll survive the end of the program: write `done` to a file, as `todo.rus` does with its tasks.
3. Let the word `pi` stand for 3.14159. Hint: `replace` in `calculate`.
