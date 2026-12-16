# [Pathweft.com](https://pathweft.com/)

Open [index.html](index.html) in a browser with JavaScript enabled. The homepage works offline with no build step. Add a device on the hill to deliver the note, then try a second route across the lake. The simulation runs in your browser and sends no messages over the network.

## Edit the site

- [index.html](index.html) contains the page, the experiment instructions and the field notes. [home.js](home.js) handles the simulation, theme switch and controls.
- [home.css](home.css) sets the layout. [palettes.css](palettes.css) pairs Golden Hour and Aurora with the wide and tall lake illustrations. [fonts.css](fonts.css) loads the local fonts.
- [assets/](assets/) includes the web copies of the [Interlace logos and favicons](../branding/). Keep these in sync with the kit when changing the artwork.
- [privacy.html](privacy.html) and [terms.html](terms.html) are the privacy policy and the terms of use of the Android app, which also carries a copy of both. [page.css](page.css) and [page.js](page.js) style them and remember the theme.

## Build and deploy

From the repository root, run `python3 website/build.py`. This recreates `target/pathweft-web/` with only the files listed in [build.py](build.py) and the project licence. Open its `index.html` to check the result. When adding an asset, include it in the build list.

The `pathweft-web` Cloudflare Worker serves [pathweft.com](https://pathweft.com/) and [www.pathweft.com](https://www.pathweft.com/). [wrangler.toml](wrangler.toml) runs the build and points Workers Static Assets at the output directory. Maintainers with an authenticated Wrangler 4 installation can run:

```sh
cd website
wrangler deploy --dry-run
wrangler deploy
```

After deployment, check both addresses, switch themes and try a delivery on narrow and wide screens.

## Credits

The original code and lake artwork use the [Apache License 2.0](../LICENSE). The Latin WOFF2 fonts are from [Fontsource](https://fontsource.org/) under the SIL Open Font License: [DM Sans](assets/fonts/dm-sans.txt), [Newsreader Italic](assets/fonts/newsreader.txt) and [IBM Plex Mono](assets/fonts/ibm-plex-mono.txt). The [wordmark](../branding/) uses outlined Inter Bold.
