# Rebuild separate map archives on a server

**For construction roads alone, rebuild only the basemap and deploy the updated viewer or style.** No new flag is needed. If you are switching from a combined archive, run all three builds once.

## Build

Run from the updated repository root with the same OSM extract for all three builds. Change `region` to match your extract. The example uses the standard Romania inputs. Keep your server’s existing basemap options and omit any optional inputs you don’t use.

```sh
set -e
region=romania
osm="data/in/$region.osm.pbf"
mkdir -p data/out
mise exec -- cargo build --release -p rustile-cli
rustile=target/release/rustile

# Basemap, z0–14, including roads under construction
"$rustile" build --osm "$osm" -o "data/out/$region.pmtiles" \
  --natural-earth data/in/natural-earth \
  --water-polygons data/in/water-polygons-split-3857 \
  --simplified-water-polygons data/in/simplified-water-polygons-split-3857 \
  --timezones data/in/timezones --importance data/in/wikimedia-importance.csv.gz

# Detailed streets, 11 layers at z15
"$rustile" build --osm "$osm" --streets-only -o "data/out/$region-streets-only.pmtiles"

# Building interiors and outlines, 5 layers at z15
"$rustile" build --osm "$osm" --indoor-only -o "data/out/$region-indoor-only.pmtiles"
```

Each `-only` flag sets both zoom limits to 15. Use one per command and leave out basemap inputs. The original `--streets` and `--indoor` flags still produce combined archives. MLT is the default. Use `--format mvt` for MVT or change the output suffix to `.mbtiles` for MBTiles.

## Serve and verify

With the bundled Compose setup, run `docker compose up -d` to apply the updated Martin sprite configuration and viewer. Open [the Romania viewer](http://localhost:8080/?source=romania) on your server host. The viewer pairs the files by name. Check the floor picker at z15 and lane detail at z16. For a custom deployment, expose all three files as separate Martin sources and keep street names and construction lines on the basemap.

## Roads under construction

OSM ways tagged `highway=construction` appear in the basemap’s `streets` layer with `kind=construction`. The optional `construction` field holds the future road class. Motorway, trunk and primary works start at z9, secondary and tertiary at z12, and other or unknown classes at z13.

The bundled viewer draws orange dashes. In a custom style, use the filter `["==", ["get", "kind"], "construction"]` on a dashed line layer, exclude that kind from ordinary road lines and casings, and keep the dashed layer visible past z16. Proposed roads are omitted.
