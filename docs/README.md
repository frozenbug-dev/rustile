# rustile documentation

Read the [introduction](content/index.mdx), [setup guide](content/setup.mdx), [contributing guide](content/contributing.mdx), [first map guide](content/first-map.mdx), [layer directory](content/layers/index.mdx), [server rebuild instructions](server-rebuild.md) or [planet build results](planet/README.md).

The searchable site uses [Fumapress](https://press.fumadocs.dev/docs) on Fumadocs. With Node.js 24 or newer, run these commands from the repository root.

```sh
cd docs
npm ci
npm run dev
```

Open [the docs](http://localhost:4321/). The docs build needs neither map downloads nor a running Martin instance. The example maps use the separate viewer on port 8080.

## Edit and verify

Edit MDX pages in `content/`. Sidebar order comes from the two `meta.json` files. For a new layer, add a directory link, a matching level-two heading, the typed fields in schema order, a JSON property sample and a JSON MapLibre style layer. Use `{}` when the feature has no properties.

```sh
npm run check
npm run build
npm start
```

The check reads the Rust layer declarations in the parent checkout, verifies the documented names, types and sample properties, and validates the style snippets with MapLibre. The production build writes the site to `dist/`.

## Publish to GitHub Pages

The [documentation workflow](../.github/workflows/docs.yml) checks pull requests and publishes [the site](https://frozenbug-dev.github.io/rustile/) when changes to the docs or workflow reach `master`. To republish, run **Documentation** from the Actions tab with `master` selected. The repository’s Pages source must be **GitHub Actions**.

The workflow uses the Pages URL for links, assets and the sitemap. To reproduce the project site build locally, run this from `docs/`.

```sh
DOCS_BASE_URL=https://frozenbug-dev.github.io/rustile npm run build
```

Only `dist/public/` is published. Leave `DOCS_BASE_URL` unset for local development at the site root.
