#!/usr/bin/env python3
"""Counts the cells in the tables measure/others.sh prints where the engine does worse than another tool.

Usage: python3 measure/others-cells.py <file holding the tables>
For each repository x group x value (missing links, wrong links, including undecidable), galpi is compared with every configuration of the other tools.
Only cells with a value on both sides count. If any cell loses, it is printed and the exit status is 1.
"""
import sys

SECTIONS = ["bare-name calls", "JSX", "calls through a package name", "calls through an operand", "constructor calls", "calls of variables holding values", "all four combined"]
METRICS = ["missing links", "wrong links", "including undecidable"]
SKIP = {"galpi", "galpi+candidates"}


def tables(text):
    """(repository, group) -> tool -> cells."""
    out, repo, title, header = {}, None, None, None
    for line in text.split("\n"):
        if line.startswith("## "):
            repo, title = line[3:].strip(), None
        elif line.startswith("### "):
            title, header = line[4:].strip(), None
        elif line.startswith("| ---"):
            continue
        elif line.startswith("|") and title:
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if header is None:
                header = cells
            else:
                out.setdefault((repo, title), {})[cells[0]] = dict(zip(header, cells))
    return out


def pct(cell):
    return float(cell[:-1]) if cell and cell.endswith("%") else None


def main():
    checked = tied = 0
    losing = []
    for (repo, section), rows in tables(open(sys.argv[1], encoding="utf-8").read()).items():
        mine = rows.get("galpi")
        if section not in SECTIONS or mine is None:
            continue
        for metric in METRICS:
            ours = pct(mine.get(metric, ""))
            for tool, row in rows.items():
                theirs = pct(row.get(metric, ""))
                if tool in SKIP or ours is None or theirs is None:
                    continue
                checked += 1
                tied += ours == theirs
                if ours > theirs:
                    losing.append(f"losing cell: {repo} / {section} / {metric}: galpi {ours:.2f}% vs {tool} {theirs:.2f}% (found {mine.get('found')} vs {row.get('found')})")
    print("\n".join(losing + [f"cells compared {checked}, losing {len(losing)}, tied {tied}"]))
    return 1 if losing else 0


if __name__ == "__main__":
    sys.exit(main())
