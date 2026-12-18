#!/usr/bin/env python3
"""measure/others.sh 가 낸 표에서 엔진이 다른 도구보다 나쁜 칸을 센다(docs/background.md 9절).

사용: python3 measure/others-cells.py <표를 담은 파일>
저장소 x 갈래 x 값(빠진 연결, 잘못된 연결, 가릴 수 없는 것까지 넣으면)마다 galpi 와 다른 도구의 모든 구성을 견준다.
두 쪽 모두 값이 있는 칸만 센다. 지는 칸이 있으면 그 칸을 찍고 1 로 끝난다.
"""
import sys

SECTIONS = ["이름만으로 부른 호출", "JSX", "패키지 이름을 거쳐 부른 호출", "대상을 거쳐 부른 호출", "값을 담은 변수를 부른 호출", "넷을 합친 것"]
METRICS = ["빠진 연결", "잘못된 연결", "가릴 수 없는 것까지 넣으면"]
SKIP = {"galpi", "galpi+후보"}


def tables(text):
    """(저장소, 갈래) -> 도구 -> 칸들."""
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
                    losing.append(f"지는 칸: {repo} / {section} / {metric}: galpi {ours:.2f}% 대 {tool} {theirs:.2f}% (찾음 {mine.get('찾음')} 대 {row.get('찾음')})")
    print("\n".join(losing + [f"견준 칸 {checked}, 지는 칸 {len(losing)}, 같은 칸 {tied}"]))
    return 1 if losing else 0


if __name__ == "__main__":
    sys.exit(main())
