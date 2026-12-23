"""What every drawn screen shares: a grid of characters with an ink for each, the frame, the waveform, and the words.

A screen is built with a Canvas and saved as two files, NAME-80x24.txt (the characters) and .ink (their colours, by the
letters of brand/screens/ink.json). Rows and columns count from 1, as terminals do. After building, draw.py checks and draws:

    python brand/tools/screens/session.py && python brand/tools/draw.py session-80x24
"""
import math
import pathlib

OUT = pathlib.Path(__file__).resolve().parents[2] / "screens"
TABS = ("Session", "Listen", "Agent", "Plugins", "Setup")
EIGHTHS = " ▁▂▃▄▅▆▇█"

# ASCII only: what each character becomes. "±" and the waiting sign get longer, so texts are changed before they are placed.
ASCII = {"−": "-", "–": "-", "±": "+/-", "►": ">", "▼": "v", "▲": "^", "←": "<", "→": ">", "↑": "^", "↓": "v", "▙▟": "|_|", "┃": "|", "│ you": ": you", "│": "|", "╱": "/", "╲": "\\",
         "└": "+", "┘": "+", "┌": "+", "┐": "+", "├": "+", "┤": "+", "┬": "+", "┴": "+", "┼": "+", "╂": "|", "─": "-", "━": "=", "╌": ".", "▁": "_", "…": "...", "×": "x", "·": "-"}
for _i, _c in enumerate(EIGHTHS[2:], 2):
    ASCII[_c] = ".:#"[0 if _i < 4 else 1 if _i < 7 else 2]


class Canvas:
    def __init__(self, cols=80, rows=24, ascii_only=False):
        self.cols, self.rows, self.ascii = cols, rows, ascii_only
        self.chars = [[" "] * cols for _ in range(rows)]
        self.inks = [[" "] * cols for _ in range(rows)]

    def words(self, s):
        if self.ascii:
            for a, b in ASCII.items():
                s = s.replace(a, b)
        return s

    def put(self, row, col, s, ink=" "):
        """Text from a column on, in one ink. Returns the column after it."""
        s = self.words(s)
        if not (1 <= row <= self.rows and 1 <= col and col + len(s) - 1 <= self.cols):
            raise ValueError(f"row {row}, column {col}: {s!r} doesn't fit in {self.cols} x {self.rows}")
        for n, ch in enumerate(s):
            self.chars[row - 1][col - 1 + n] = ch
            self.inks[row - 1][col - 1 + n] = ink
        return col + len(s)

    def parts(self, row, col, *parts):
        """Pieces one after another: "plain text" or ("text", ink)."""
        for p in parts:
            col = self.put(row, col, *((p, " ") if isinstance(p, str) else p))
        return col

    def right(self, row, s, ink=" ", end=None):
        """Text that ends at a column, by default the last but one."""
        s = self.words(s)
        return self.put(row, (end or self.cols - 1) - len(s) + 1, s, ink)

    def line(self, row, col, width, ends="──", ink="l"):
        self.put(row, col, ends[0] + "─" * (width - 2) + ends[1], ink)

    def box(self, top, left, bottom, right, title="", ink="l"):
        self.line(top, left, right - left + 1, "┌┐", ink)
        self.line(bottom, left, right - left + 1, "└┘", ink)
        for r in range(top + 1, bottom):
            self.put(r, left, "│", ink)
            self.put(r, right, "│", ink)
        if title:
            self.put(top, left + 2, f" {title} ", "q")

    def lane(self, bottom, col, values, ink, rows=2, top=.55):
        """A waveform: one column per value (0 to 1), growing up from the bottom row; top is the value that fills it."""
        for n, v in enumerate(values):
            e = min(8 * rows, round(v / top * 8 * rows)) if v > .012 else 0
            for r in range(rows):
                h = max(0, min(8, e - 8 * r))
                if h:
                    self.put(bottom - r, col + n, EIGHTHS[h], ink)
                elif r == 0:
                    self.put(bottom, col + n, "▁", "l")

    def bar(self, row, col, width, filled, mark, ink="g"):
        """A meter: filled columns of width, and the target's mark at a column of it."""
        self.put(row, col, "━" * filled, ink)
        self.put(row, col + filled, "─" * (width - filled), "l")
        self.put(row, col + mark, "┃", "T")

    def frame(self, tab, keys, project="interview.tapeh.json", length="14.0 s", agent="Claude Code connected, idle", waiting=1, agent_ink="q"):
        """The two lines on top and the keys at the bottom. keys: (key, what it does); "? keys" and "q quit" are added."""
        self.put(1, 2, "tapehand", "H")
        end = self.put(1, 13, project, "*")
        if length:
            self.put(1, end + 3, length)
        self.right(1, agent, agent_ink)
        col = 2
        for n, name in enumerate(TABS, 1):
            s = f"[{n} {name}]" if name == tab else f"{n} {name}"
            col = self.put(2, col, s, "1" if name == tab else "q") + 2
        if waiting:
            self.right(2, f" {waiting} waiting for approval ", "2")
        else:
            self.right(2, "nothing waits", "q")
        col = 2
        for key, what in (*keys, ("?", "keys"), ("q", "quit")):
            col = self.put(self.rows, self.put(self.rows, col, key, "*") + 1, what, "q") + 2

    def save(self, name):
        name = f"{name}-{self.cols}x{self.rows}"
        for ext, g in ((".txt", self.chars), (".ink", self.inks)):
            lines = ["".join(r) for r in g]
            (OUT / (name + ext)).write_bytes(("\n".join(l if ext == ".txt" else l.rstrip() for l in lines) + "\n").encode())
        return name
