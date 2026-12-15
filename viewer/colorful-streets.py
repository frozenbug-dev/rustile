"""Build viewer/colorful-streets.json from VersaTiles colorful and viewer/streets.json.

    curl -fsSL https://github.com/versatiles-org/versatiles-style/releases/download/v9.1.3/styles.tar.gz \\
      | tar xz -C /tmp colorful/style.json
    python3 viewer/colorful-streets.py /tmp/colorful/style.json viewer/streets.json viewer/colorful-streets.json

Rerun it whenever viewer/streets.json changes.
"""

import json
import re
import sys

colorful_path, streets_path, out_path = sys.argv[1:4]
base = json.load(open(colorful_path))
streets = json.load(open(streets_path))

SRC = "streets"  # Martin source id = archive file stem; holds Shortbread + street layers
# Colorful's road lines cross-fade into the detailed streets over this zoom range.
# The detail comes from z15 tiles; at z15 itself colorful's lines read better.
FADE = (15.5, 16.5)
OPACITY = {
    "fill": ["fill-opacity"],
    "line": ["line-opacity"],
    "symbol": ["icon-opacity", "text-opacity"],
    "circle": ["circle-opacity", "circle-stroke-opacity"],
}


def stops(value):
    """Opacity as (zoom, value) stops, or None when it depends on feature data."""
    if value is None:
        return [(0, 1.0)]
    if isinstance(value, (int, float)):
        return [(0, float(value))]
    if value[:3] == ["interpolate", ["linear"], ["zoom"]] and all(
        isinstance(v, (int, float)) for v in value[3:]
    ):
        return list(zip(value[3::2], value[4::2]))
    return None


def at(points, z):
    if z <= points[0][0]:
        return points[0][1]
    for (z0, v0), (z1, v1) in zip(points, points[1:]):
        if z <= z1:
            return v0 + (v1 - v0) * (z - z0) / (z1 - z0)
    return points[-1][1]


def fade(layer, fade_in):
    """Multiply the layer's opacity by a linear ramp over FADE (0 to 1 when fading in)."""
    for prop in OPACITY.get(layer["type"], []):
        paint = layer.setdefault("paint", {})
        points = stops(paint.get(prop))
        if points is None:
            raise SystemExit(f"{layer['id']}: cannot fade data-driven {prop}")
        ramp = [(FADE[0], 0.0 if fade_in else 1.0), (FADE[1], 1.0 if fade_in else 0.0)]
        zooms = sorted({z for z, _ in points} | set(FADE))
        out = ["interpolate", ["linear"], ["zoom"]]
        for z in zooms:
            out += [z, round(at(points, z) * at(ramp, z), 4)]
        paint[prop] = out

style = {
    "version": 8,
    "name": "rustile colorful + streets",
    "metadata": {
        "license": "https://creativecommons.org/publicdomain/zero/1.0/",
        "derived-from": "VersaTiles colorful v9.1.3 (https://github.com/versatiles-org/versatiles-style)",
    },
    "center": [26.0866, 44.4523],
    "zoom": 16,
    "glyphs": base["glyphs"],
    "sprite": [
        {"id": "base", "url": "https://tiles.versatiles.org/assets/sprites/base"},
        {"id": "streets", "url": "/sprite/arrows,patterns"},
    ],
    "sources": {
        SRC: {
            "type": "vector",
            "url": f"/{SRC}",
            "encoding": "mlt",  # rustile builds MLT by default; MapLibre assumes MVT without this
            "attribution": "© OpenStreetMap contributors",
        }
    },
}

# Generic road lines that the detailed street geometry replaces. Tracks,
# rails, runways and taxiways have no detailed counterpart and stay.
replaced = re.compile(r"^(tunnel-|bridge-)?(street|way)-(?!track)")


def retarget(layer):
    if layer.get("source") == "versatiles-shortbread":
        layer["source"] = SRC
    return layer


layers = []
for layer in base["layers"]:
    if layer.get("source") == "versatiles-landcover":
        continue  # a separate VersaTiles source that rustile does not produce
    layer = retarget(layer)
    lid = layer["id"]
    if replaced.match(lid) or lid in ("bridge", "street-pedestrian-zone"):
        layer["maxzoom"] = FADE[1]
        fade(layer, fade_in=False)
    if lid.startswith("marking-oneway"):
        layer["maxzoom"] = 17  # lane arrows take over from z17
    if lid == "background":
        layers.append(layer)
        continue
    # Ground and tunnel detail replaces colorful's road lines. Bridge decks and
    # shadows go below colorful's bridge rails, so trams on a bridge show on its
    # deck; the bridge roads go above colorful's rails, so railway yards pass
    # underneath overpasses.
    group = None
    if lid == "slot-below-streets":
        group = "ground"
    elif lid.startswith("bridge-") and not any(l["id"] == "detail-bridge-deck" for l in layers):
        group = "deck"
    elif lid == "slot-below-symbols":
        group = "bridge"
    for s in streets["layers"] if group else []:
        sid = s["id"]
        kind = (
            "deck" if sid in ("bridge-shadow", "bridge-deck")
            else "bridge" if sid.startswith("bridge-")
            else "ground"
        )
        if s["type"] == "background" or kind != group:
            continue
        s = json.loads(json.dumps(s))
        s["source"] = SRC
        s["minzoom"] = max(FADE[0], s.get("minzoom", 0))
        if s["minzoom"] < FADE[1]:
            fade(s, fade_in=True)
        icon = s.get("layout", {}).get("icon-image")
        if isinstance(icon, str):
            s["layout"] = dict(s["layout"], **{"icon-image": "streets:" + icon})
        pattern = s.get("paint", {}).get("fill-pattern")
        if pattern is not None:
            # Sprite ids get the "streets:" prefix, also inside zoom steps.
            prefixed = json.loads(re.sub(r'"(sett-[a-z-]+)"', r'"streets:\1"', json.dumps(pattern)))
            s["paint"] = dict(s["paint"], **{"fill-pattern": prefixed})
        s["id"] = "detail-" + sid
        layers.append(s)
    layers.append(layer)

# Enhancements over colorful:
for layer in layers:
    lid = layer["id"]
    paint = layer.setdefault("paint", {}) if layer["type"] != "background" else layer["paint"]
    layout = layer.setdefault("layout", {})
    # Street labels stay readable on dark asphalt: a stronger halo and larger text
    # once the detailed roads are visible.
    if lid.startswith("label-street-") and layer["type"] == "symbol":
        paint["text-halo-color"] = "#ffffff"
        paint["text-halo-width"] = 2
        paint["text-halo-blur"] = 0.5
        size = layout.get("text-size")
        if isinstance(size, list) and size[:3] == ["interpolate", ["linear"], ["zoom"]]:
            layout["text-size"] = size + [19, size[-1] + 4]
    # Labels and icons keep scaling past z18 for the lane-level view.
    if lid.startswith("label-place-") and layer.get("maxzoom", 24) >= 18:
        layer.pop("maxzoom", None)

style["layers"] = layers
json.dump(style, open(out_path, "w"), indent=1, ensure_ascii=False)
print(len(layers), "layers")
