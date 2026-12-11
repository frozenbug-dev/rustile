"""Compares every tile of two MBTiles archives, streaming both in key order.

Usage: python3 -I mbtiles_equal.py <a.mbtiles> <b.mbtiles>
Prints tile counts, tiles only in one archive, and tiles that differ, per zoom.
"""
import sqlite3
import sys
from collections import Counter

QUERY = (
    "SELECT s.zoom_level, s.tile_column, s.tile_row, d.tile_data FROM tiles_shallow s "
    "JOIN tiles_data d ON s.tile_data_id = d.tile_data_id "
    "ORDER BY s.zoom_level, s.tile_column, s.tile_row"
)


def rows(path):
    db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    db.execute("PRAGMA mmap_size=0")
    yield from db.execute(QUERY)


def main(a_path, b_path):
    a, b = rows(a_path), rows(b_path)
    count = Counter()
    only_a, only_b, differ = Counter(), Counter(), Counter()
    ra, rb = next(a, None), next(b, None)
    while ra is not None or rb is not None:
        ka = ra[:3] if ra is not None else None
        kb = rb[:3] if rb is not None else None
        if kb is None or (ka is not None and ka < kb):
            only_a[ka[0]] += 1
            ra = next(a, None)
        elif ka is None or kb < ka:
            only_b[kb[0]] += 1
            rb = next(b, None)
        else:
            count[ka[0]] += 1
            if ra[3] != rb[3]:
                differ[ka[0]] += 1
            ra, rb = next(a, None), next(b, None)
    print("zoom both only_a only_b differ")
    for z in sorted(set(count) | set(only_a) | set(only_b)):
        print(z, count[z], only_a[z], only_b[z], differ[z])
    print("total", sum(count.values()), sum(only_a.values()), sum(only_b.values()), sum(differ.values()))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
