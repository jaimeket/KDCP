#!/usr/bin/env python3
"""Draws the benchmark charts in src/docs/charts/ (light and dark SVGs).

Run it from anywhere after changing the numbers below, and change the tables in README.md and
src/docs/benchmarks.md to match: python3 src/scripts/benchmark_charts.py
"""
from html import escape
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "docs" / "charts"
FONT = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif"
THEMES = {
    "light": dict(ink="#1f2328", soft="#59636e", axis="#d1d9e0", kdcp="#b07d00", other="#afb8c1"),
    "dark": dict(ink="#f0f6fc", soft="#9198a1", axis="#3d444d", kdcp="#efc041", other="#656c76"),
}
WIDTH, LEFT, RIGHT = 760, 196, 70  # the name column and the room for a value after the longest bar
BAR, ROW, HEAD, GAP = 20, 28, 30, 16

# name: (title, unit, digits, [(group, result, [(row, mean value, is it the highlighted one?)])])
CHARTS = {
    "speed": ("Time to make the DCP (shorter is better)", "s", 0, [
        ("2K, 60 s of film, against easyDCP", "2.1× faster", [
            ("KDCP Standard", 28.7, True), ("easyDCP Creator+", 59.3, False)]),
        ("2K, 60 s of film, against DCP-o-matic", "2.5× faster", [
            ("KDCP Maximum", 41.0, True), ("DCP-o-matic", 100.45, False)]),
        ("4K, 30 s of film, against easyDCP", "2.3× faster", [
            ("KDCP Standard", 52.9, True), ("easyDCP Creator+", 124.0, False)]),
        ("4K, 30 s of film, against DCP-o-matic", "3.9× faster", [
            ("KDCP Maximum", 57.8, True), ("DCP-o-matic", 228.2, False)]),
    ]),
    "progress": ("KDCP Standard, 1.1 against 1.0 (shorter is better)", "s", 0, [
        ("2K, 60 s of film", "1.7× faster", [
            ("KDCP 1.1", 28.7, True), ("KDCP 1.0", 50.0, False)]),
        ("4K, 30 s of film", "1.8× faster", [
            ("KDCP 1.1", 52.9, True), ("KDCP 1.0", 94.2, False)]),
    ]),
    "encoder": ("JPEG2000 encoder alone (longer is better)", "fps", 1, [
        ("2K Scope, 150 Mbit/s", "2.1× faster", [
            ("KDCP", 38.0, True), ("OpenJPEG 2.5", 17.9, False)]),
        ("4K Scope, 250 Mbit/s", "2.6× faster", [
            ("KDCP", 14.1, True), ("OpenJPEG 2.5", 5.4, False)]),
    ]),
    "gpu": ("Picture prepared on the GPU or the CPU (longer is better)", "fps", 1, [
        ("2K, Standard", "+69%", [("GPU", 59.0, True), ("CPU", 35.0, False)]),
        ("2K, Maximum", "+41%", [("GPU", 41.5, True), ("CPU", 29.4, False)]),
        ("4K, Standard", "+66%", [("GPU", 15.6, True), ("CPU", 9.4, False)]),
        ("4K, Maximum", "+52%", [("GPU", 14.6, True), ("CPU", 9.6, False)]),
    ]),
}


def bar(x, y, w, h, colour, r=4):
    """Square at the baseline, rounded at the data end."""
    return (f'<path fill="{colour}" d="M{x} {y}h{w - r:.1f}a{r} {r} 0 0 1 {r} {r}v{h - 2 * r}'
            f'a{r} {r} 0 0 1 -{r} {r}h-{w - r:.1f}z"/>')


def draw(chart, theme):
    title, unit, digits, groups = chart
    top = max(value for _, _, rows in groups for _, value, _ in rows)
    scale = (WIDTH - LEFT - RIGHT) / top
    body, y = [], 44
    for name, result, rows in groups:
        body.append(f'<text x="0" y="{y + 15}" font-size="15" fill="{theme["soft"]}">{escape(name)}'
                    f'<tspan dx="10" font-weight="600" fill="{theme["ink"]}">{escape(result)}</tspan></text>')
        y += HEAD
        body.append(f'<path stroke="{theme["axis"]}" d="M{LEFT - .5} {y - 2}V{y + ROW * len(rows) - 6}"/>')
        for label, value, highlight in rows:
            weight = ' font-weight="600"' if highlight else ""
            end = LEFT + value * scale
            body.append(f'<text x="{LEFT - 12}" y="{y + 15}" font-size="15" text-anchor="end"{weight} '
                        f'fill="{theme["ink"]}">{escape(label)}</text>')
            body.append(bar(LEFT, y, value * scale, BAR, theme["kdcp" if highlight else "other"]))
            body.append(f'<text x="{end + 8:.1f}" y="{y + 15}" font-size="15"{weight} '
                        f'fill="{theme["ink"]}">{value:.{digits}f} {unit}</text>')
            y += ROW
        y += GAP
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {y - GAP}" width="{WIDTH}" '
            f'height="{y - GAP}" role="img" font-family="{FONT}">\n<title>{escape(title)}</title>\n'
            f'<text x="0" y="18" font-size="17" font-weight="600" fill="{theme["ink"]}">{escape(title)}</text>\n'
            + "\n".join(body) + "\n</svg>\n")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    for name, chart in CHARTS.items():
        for mode, theme in THEMES.items():
            (OUT / f"{name}-{mode}.svg").write_text(draw(chart, theme), encoding="utf-8")
