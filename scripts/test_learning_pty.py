#!/usr/bin/env python3
"""Real Unix PTY end-to-end test of the learning loop: table grades, Learn, Progress.

No third-party Python packages or API keys required. A tiny terminal emulator
keeps the current screen so assertions read what a player sees, row by row.
"""
import codecs
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unicodedata

BINARY = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/openfelt").resolve()
VERBOSE = os.environ.get("OPENFELT_PTY_VERBOSE") == "1"
SCREENS = os.environ.get("OPENFELT_PTY_SCREENS") == "1"
CSI = re.compile(r"\x1b\[([0-?]*)([ -/]*)([@-~])")
INCOMPLETE_CSI = re.compile(r"\x1b\[[0-?]*[ -/]*")
ZERO_WIDTH = {"\ufe0e", "\ufe0f", "\u200d"}


def char_width(ch):
    if ch in ZERO_WIDTH or unicodedata.combining(ch):
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


class Screen:
    """Just enough of a VT100 to follow ratatui/crossterm output."""

    def __init__(self, cols, rows):
        self.resize(cols, rows)
        self.pending = ""

    def resize(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.cells = [[" "] * cols for _ in range(rows)]
        self.x = self.y = 0

    def put(self, ch):
        width = char_width(ch)
        if width == 0:
            return
        if self.x >= self.cols:
            self.x = 0
            self.y = min(self.y + 1, self.rows - 1)
        self.cells[self.y][self.x] = ch
        if width == 2 and self.x + 1 < self.cols:
            self.cells[self.y][self.x + 1] = ""
        self.x += width

    def feed(self, data):
        text = self.pending + data
        self.pending = ""
        i = 0
        while i < len(text):
            ch = text[i]
            if ch == "\x1b":
                match = CSI.match(text, i)
                if match:
                    self.csi(match.group(1), match.group(3))
                    i = match.end()
                    continue
                incomplete = i + 1 >= len(text) or (
                    text[i + 1] == "[" and INCOMPLETE_CSI.fullmatch(text, i)
                )
                if incomplete:
                    # The sequence continues in the next chunk.
                    self.pending = text[i:]
                    return
                i += 2
                continue
            if ch == "\r":
                self.x = 0
            elif ch == "\n":
                self.y = min(self.y + 1, self.rows - 1)
            elif ch >= " ":
                self.put(ch)
            i += 1

    def csi(self, params, final):
        if params.startswith("?"):
            return
        nums = [int(p) if p.isdigit() else 0 for p in params.split(";")] if params else []
        if final in "Hf":
            row = nums[0] if nums and nums[0] else 1
            col = nums[1] if len(nums) > 1 and nums[1] else 1
            self.y = min(max(row - 1, 0), self.rows - 1)
            self.x = min(max(col - 1, 0), self.cols - 1)
        elif final == "J":
            mode = nums[0] if nums else 0
            if mode in (2, 3):
                self.cells = [[" "] * self.cols for _ in range(self.rows)]
        elif final == "K":
            for x in range(self.x, self.cols):
                self.cells[self.y][x] = " "
        elif final == "C":
            self.x = min(self.x + (nums[0] if nums and nums[0] else 1), self.cols - 1)
        elif final == "G":
            self.x = min(max((nums[0] if nums and nums[0] else 1) - 1, 0), self.cols - 1)

    def lines(self):
        return ["".join(row) for row in self.cells]

    def text(self):
        return "\n".join(self.lines())


class App:
    def __init__(self, root, *args, cols=80, rows=30):
        self.root = Path(root)
        self.screen = Screen(cols, rows)
        self.master, slave = pty.openpty()
        self.set_size(cols, rows)
        env = dict(os.environ)
        env.pop("OPENAI_API_KEY", None)
        env.pop("ANTHROPIC_API_KEY", None)
        env["TERM"] = "xterm-256color"
        env["RAYON_NUM_THREADS"] = "2"

        def terminal_session():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.process = subprocess.Popen(
            [str(BINARY), "--data-dir", str(root), *args],
            stdin=slave, stdout=slave, stderr=slave, env=env,
            preexec_fn=terminal_session,
        )
        os.close(slave)
        self.raw = b""
        self.decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
        self.read(0.2)

    def set_size(self, cols, rows):
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def resize(self, cols, rows):
        self.set_size(cols, rows)
        self.screen.resize(cols, rows)
        os.kill(self.process.pid, signal.SIGWINCH)

    def read(self, seconds=0.1):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if not select.select([self.master], [], [], max(0, deadline - time.monotonic()))[0]:
                continue
            try:
                data = os.read(self.master, 65536)
            except OSError:
                break
            if not data:
                break
            self.raw += data
            self.screen.feed(self.decoder.decode(data))

    def text(self):
        return self.screen.text()

    def flat(self):
        """Screen text with runs of spaces collapsed, for phrases that may wrap."""
        return " ".join(self.text().split())

    def dump(self, label=""):
        print(f"----- {label} -----")
        print(self.text())

    def wait_for(self, *needles, timeout=15, flat=False):
        """Waits until any needle is on screen; returns the one found."""
        deadline = time.monotonic() + timeout
        while True:
            shown = self.flat() if flat else self.text()
            for needle in needles:
                if needle in shown:
                    if SCREENS:
                        self.read(0.2)
                        self.dump(needle)
                    return needle
            if time.monotonic() > deadline or self.process.poll() is not None:
                self.dump("timeout")
                raise AssertionError(f"none of {needles!r} appeared")
            self.read(0.05)

    def wait_until(self, predicate, what, timeout=15):
        deadline = time.monotonic() + timeout
        while not predicate():
            if time.monotonic() > deadline or self.process.poll() is not None:
                self.dump("timeout")
                raise AssertionError(f"timed out waiting for {what}")
            self.read(0.05)

    def send(self, keys):
        os.write(self.master, keys.encode())
        self.read(0.05)

    def quit(self):
        self.send("q")
        self.process.wait(timeout=5)
        self.read(0.05)
        assert self.process.returncode == 0, self.text()
        assert b"\x1b[?1049l" in self.raw, "terminal alternate screen was not restored"
        os.close(self.master)


def jsonl(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def decisions(root):
    path = Path(root) / "decisions.jsonl"
    return jsonl(path) if path.exists() else []


GRADE_WORDS = ("Best move", "Correct move", "Inaccuracy", "Wrong move", "Blunder", "Not graded")
MISTAKE_WORDS = ("Inaccuracy", "Wrong move", "Blunder")
# Fold, call, call, minimum raise, fold, typed raise, call: enough variety that
# chart and estimate grades both appear and some decisions are mistakes. "r9"
# types 9 over the prefilled minimum (9 is not a preset key).
ACTIONS = ["f", "c", "c", "r\r", "f", "r9\r", "c"]
# Words that must never reach the panel: a second verdict beside the grade, or
# internal identifiers and mangled band names from the coaching copy.
PANEL_BANNED = ("GOOD DECISION", "QUESTIONABLE DECISION", "UNCERTAIN", "check_call", "rangeing")
# Placement: the right key differs between questions.
PLACEMENT_KEYS = "23231"


def panel_rows(app):
    """Rows inside the AFTER YOUR DECISION box, without its border."""
    lines = app.screen.lines()
    for top, line in enumerate(lines):
        if "AFTER YOUR DECISION" in line:
            rows = []
            for row in lines[top + 1:]:
                if row.lstrip().startswith(("└", "╰")):
                    break
                rows.append(row)
            return rows
    return []


def check_panel(app):
    """The Learn pace grade panel: a grade headline first, nothing clipped."""
    rows = panel_rows(app)
    assert rows, app.text()
    first = rows[0].strip("│ ")
    if not any(word in first for word in GRADE_WORDS):
        app.dump("panel")
        raise AssertionError(f"grade headline missing: {first!r}")
    for row in rows:
        assert len(row) <= app.screen.cols
        assert row.startswith("│") and row.endswith("│"), f"panel row overflows: {row!r}"
    for row in rows[:3]:
        assert not row.rstrip(" │").endswith("…"), f"grade line clipped: {row!r}"
    for banned in PANEL_BANNED:
        assert banned not in "\n".join(rows), f"{banned!r} in the panel:\n" + "\n".join(rows)
    return [row.strip("│").strip() for row in rows]


def settle_panel(app, timeout=30):
    """Waits until the grade and the equity worker have both finished."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        rows = panel_rows(app)
        if rows and not any("calculating" in r or "Grading" in r for r in rows):
            return
        app.read(0.05)
    app.dump("panel never settled")
    raise AssertionError("grade panel never settled")


def play(app, want_mistake=True, max_decisions=120, min_decisions=6):
    """Plays Learn pace hands with a fixed action cycle until a mistake is queued."""
    made = 0
    panels = []
    queue_path = app.root / "review_queue.json"
    turn = 0
    while True:
        app.read(0.05)
        shown = app.text()
        if "CONFIRM ALL-IN" in shown:
            app.send("\r")
            app.wait_until(lambda: "CONFIRM ALL-IN" not in app.text(), "all-in confirmed")
        elif "Enter continue" in shown:
            settle_panel(app)
            rows = check_panel(app)
            panels.append(rows)
            if VERBOSE:
                print("\n".join(rows[:3]))
            app.send("\r")
            app.wait_until(lambda: "Enter continue" not in app.text(), "hand resumed")
        elif "YOUR TURN" in shown:
            keys = ACTIONS[turn % len(ACTIONS)]
            if keys == "f" and "c  CHECK" in shown:
                keys = "c"  # folding is only legal facing a bet
            turn += 1
            before = len(decisions(app.root))
            app.send(keys)
            app.wait_until(
                lambda: len(decisions(app.root)) > before or "CONFIRM ALL-IN" in app.text(),
                f"a decision after {keys!r}",
            )
            if len(decisions(app.root)) > before:
                made += 1
                if keys == "r9\r":
                    check_typed_raise(decisions(app.root)[-1])
                # Learn pace pauses after every accepted decision; wait for
                # the redraw so a stale YOUR TURN is never acted on.
                app.wait_for("Enter continue")
        elif "Enter · next hand" in shown:
            queued = json.loads(queue_path.read_text())["items"] if queue_path.exists() else []
            if made >= min_decisions and (queued or not want_mistake) or made >= max_decisions:
                return made, panels
            app.send("\r")
            app.wait_until(lambda: "Enter · next hand" not in app.text(), "next hand")


RANKS = {"Two": "2", "Three": "3", "Four": "4", "Five": "5", "Six": "6", "Seven": "7",
         "Eight": "8", "Nine": "9", "Ten": "10", "Jack": "J", "Queen": "Q", "King": "K",
         "Ace": "A"}
SUITS = {"Spades": "♠", "Hearts": "♥", "Diamonds": "♦", "Clubs": "♣"}


def card_pair(item):
    """A saved spot's hole cards as the Learn screen prints them."""
    return tuple(RANKS[c["rank"]] + SUITS[c["suit"]] for c in item["observation"]["hole_cards"])


def check_typed_raise(record):
    """Typing 9 in the raise box means 9 (clamped to the legal range)."""
    decision = record["decision"]
    action = decision["accepted_action"]
    amount = next(iter(action.values())) if isinstance(action, dict) else None
    legal = decision["observation"]["legal"]
    low = legal.get("min_raise_to") or legal.get("min_bet_to") or 0
    assert amount is not None and amount <= max(9, low), (action, legal)


def finish_one_hand(app):
    """Folds the first decision and continues to the end of the hand."""
    app.wait_for("YOUR TURN")
    app.send("f")
    app.wait_for("Enter continue")
    app.send("\r")
    app.wait_for("Enter · next hand", timeout=30)


def main():
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="openfelt-learning-pty-") as tmp:
        root = Path(tmp) / "learn"
        # --save-settings writes default settings (Learn pace), so there is no
        # first-run setup screen.
        app = App(root, "--seats", "2", "--save-settings")
        app.wait_for("YOUR TURN")
        made, panels = play(app)
        assert "L · learn" in app.text(), "the hand result must show the Learn key"
        mistakes = [p[0] for p in panels if any(w in p[0] for w in MISTAKE_WORDS)]
        assert mistakes, [p[0] for p in panels]
        equity = [p[1] for p in panels if len(p) > 1 and "you win" in p[1]]
        assert equity, panels
        beats = [p[2] for p in panels if len(p) > 2 and p[2].startswith(("Ahead of you", "Beats you"))]
        assert beats, panels
        print(f"PASS: Learn pace grade panel on {made} decisions, {len(mistakes)} mistakes "
              f"(e.g. {mistakes[0]!r}), equity and what-beats-you lines fit 80 columns")

        grades = jsonl(root / "grades.jsonl")
        assert grades and all("graded" in g for g in grades), grades
        queue = json.loads((root / "review_queue.json").read_text())
        assert queue["items"], queue
        json.loads((root / "skills.json").read_text())
        assert any(d.get("feedback", {}).get("graded") for d in decisions(root)), \
            "the decision record must carry the grade"
        print(f"PASS: {len(grades)} grades saved, {len(queue['items'])} spots queued")

        # Learn between hands: placement first, then the skill map.
        app.send("l")
        app.wait_for("Five quick questions")
        app.send("\r")
        for number, key in enumerate(PLACEMENT_KEYS, start=1):
            app.wait_for(f"Question {number} of 5")
            app.send(key)
        app.wait_for("5 of 5 correct.")
        app.send("\r")
        app.wait_for("Poker fundamentals")
        assert "Starting hands" in app.text()
        app.send("\x1b")
        # New spots come back the next day: nothing is due yet.
        app.wait_for("No spots due")
        app.send("\x1b")
        app.wait_for("Enter · next hand")
        app.quit()
        print("PASS: L opens Learn; placement, answers and skill map; nothing due on day one")

        # Simulate the next day: make every saved spot due now.
        queue = json.loads((root / "review_queue.json").read_text())
        for item in queue["items"]:
            item["due_day"] = item["created_day"]
        (root / "review_queue.json").write_text(json.dumps(queue))
        before = {item["id"]: (item["box_number"], item["due_day"]) for item in queue["items"]}

        app = App(root)
        finish_one_hand(app)
        app.send("l")
        app.wait_for("[Enter] start")
        assert "Five quick questions" not in app.text(), "placement is offered only once"
        app.send("\r")
        app.wait_for("What do you do?")
        shown_cards = re.search(r"Your cards: (\S+) (\S+)", app.text())
        assert shown_cards, app.text()
        saved_hands = [card_pair(item) for item in queue["items"]]
        assert shown_cards.groups() in saved_hands, (shown_cards.groups(), saved_hands)
        app.send("1")
        app.wait_for("You chose")
        result = app.text()
        assert any(word in result for word in GRADE_WORDS), result
        assert "Comes back in" in result or "Mastered" in result, result
        # The one-line reason belongs to the spot just shown, not the table
        # action ("Folded.", "Raised to 9.").
        item = next(i for i in queue["items"] if card_pair(i) == shown_cards.groups())
        key = next(r for r in item["graded"]["reasons"][1:] if not r.startswith("Better:"))
        inner = " ".join(w.strip("│") for w in result.split() if w.strip("│"))
        assert " ".join(key.split()[:6]) in inner, (key, result)
        assert item["graded"]["reasons"][0] not in inner, result
        app.send("?")
        app.wait_for("[?] hide")
        app.send("\x1b")
        app.wait_for("Answered this visit: 1")
        app.send("p")
        app.wait_for("PROGRESS")
        app.wait_for("Learn:", flat=True)
        app.send("\x1b")
        app.wait_for("Answered this visit: 1")
        app.send("\x1b")
        app.wait_for("Enter · next hand")
        app.resize(100, 36)
        app.read(0.3)
        app.wait_for("Enter · next hand")
        app.resize(80, 30)
        app.read(0.3)
        app.wait_for("Enter · next hand")
        app.quit()
        after = json.loads((root / "review_queue.json").read_text())
        moved = [
            item for item in after["items"]
            if item.get("attempts") and before[item["id"]] != (item["box_number"], item["due_day"])
        ]
        assert moved or after.get("graduated"), (before, after)
        assert after["answered"]["count"] == 1, after["answered"]
        assert json.loads((root / "skills.json").read_text())["placement_done"] is True
        stats = subprocess.check_output([str(BINARY), "--data-dir", str(root), "--stats"], text=True)
        assert "Poker fundamentals" in stats and "Learn:" in stats, stats
        print("PASS: due spot answered, box and due day moved, progress, resize 100x36 and back, Q")

        # Skip placement in a fresh data folder.
        root = Path(tmp) / "skip"
        app = App(root, "--seats", "2", "--save-settings")
        finish_one_hand(app)
        app.send("l")
        app.wait_for("Five quick questions")
        app.send("s")
        app.wait_for("[P] progress")
        app.send("p")
        app.wait_for("Poker fundamentals")
        app.send("\x1b")
        app.wait_for("[P] progress")
        app.send("\x1b")
        app.wait_for("Enter · next hand")
        app.quit()
        assert json.loads((root / "skills.json").read_text())["placement_done"] is True
        print("PASS: placement can be skipped with S")

        # Play pace: the grade headline arrives as status; no panel, no equity.
        root = Path(tmp) / "play"
        root.mkdir(parents=True)
        # Start from the settings the app itself saved for the skip run.
        saved = json.loads((Path(tmp) / "skip" / "settings.json").read_text())
        saved["practice_pace"] = "play"
        (root / "settings.json").write_text(json.dumps(saved))
        app = App(root)
        seen = False
        for _ in range(12):
            app.wait_for("YOUR TURN", "Enter · next hand", timeout=30)
            if "Enter · next hand" in app.text():
                app.send("\r")
                continue
            app.send("c")
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and not seen:
                app.read(0.05)
                shown = app.flat()
                assert "AFTER YOUR DECISION" not in shown, app.text()
                assert "you win" not in shown, app.text()
                seen = "Last decision:" in shown
            if seen:
                break
        assert seen, app.text()
        app.quit()
        print("PASS: Play pace shows the grade headline as status and no panel")
    print(f"All learning-loop PTY tests passed in {time.monotonic() - started:.1f}s.")


if __name__ == "__main__":
    main()
