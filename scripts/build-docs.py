#!/usr/bin/env python3
"""Generate localized static documentation pages and sitemap.xml for GitHub Pages.

Usage:
    python3 scripts/build-docs.py          # Generate docs/ pages and sitemap.xml
    python3 scripts/build-docs.py --check  # Verify generated files are up to date
"""

from __future__ import annotations

import argparse
import html
import json
import re
import sys
from pathlib import Path

BASE_URL = "https://t0mg.github.io/yasumuOS/"

LOCALES = [
    {
        "code": "en",
        "html_lang": "en",
        "hreflang": "en",
        "og_locale": "en_US",
        "label": "English",
        "subdir": "",
        "analytics_page": "home",
    },
    {
        "code": "fr",
        "html_lang": "fr",
        "hreflang": "fr",
        "og_locale": "fr_FR",
        "label": "Français",
        "subdir": "fr",
        "analytics_page": "home-fr",
    },
    {
        "code": "es",
        "html_lang": "es",
        "hreflang": "es",
        "og_locale": "es_ES",
        "label": "Español",
        "subdir": "es",
        "analytics_page": "home-es",
    },
    {
        "code": "de",
        "html_lang": "de",
        "hreflang": "de",
        "og_locale": "de_DE",
        "label": "Deutsch",
        "subdir": "de",
        "analytics_page": "home-de",
    },
    {
        "code": "ja",
        "html_lang": "ja",
        "hreflang": "ja",
        "og_locale": "ja_JP",
        "label": "日本語",
        "subdir": "ja",
        "analytics_page": "home-ja",
    },
    {
        "code": "zh",
        "html_lang": "zh-Hans",
        "hreflang": "zh-Hans",
        "og_locale": "zh_CN",
        "label": "简体中文",
        "subdir": "zh",
        "analytics_page": "home-zh",
    },
]

PLACEHOLDER_RE = re.compile(r"\{\{([a-z0-9_]+)\}\}")


def canonical_url(locale: dict[str, str]) -> str:
    return BASE_URL if not locale["subdir"] else f"{BASE_URL}{locale['subdir']}/"


def relative_href(src_locale: dict[str, str], dst_locale: dict[str, str]) -> str:
    if src_locale["code"] == dst_locale["code"]:
        return "./"
    if not src_locale["subdir"]:
        return f"{dst_locale['subdir']}/"
    if not dst_locale["subdir"]:
        return "../"
    return f"../{dst_locale['subdir']}/"


def render_hreflang_links() -> str:
    lines = [
        f'<link rel="alternate" hreflang="{loc["hreflang"]}" href="{canonical_url(loc)}">'
        for loc in LOCALES
    ]
    lines.append(f'<link rel="alternate" hreflang="x-default" href="{BASE_URL}">')
    return "\n".join(lines)


def render_og_locale_alternates(current: dict[str, str]) -> str:
    return "\n".join(
        f'<meta property="og:locale:alternate" content="{loc["og_locale"]}">'
        for loc in LOCALES
        if loc["code"] != current["code"]
    )


def render_lang_nav(current: dict[str, str]) -> str:
    lines = []
    for loc in LOCALES:
        href = relative_href(current, loc)
        attrs = [
            f'href="{href}"',
            f'hreflang="{loc["hreflang"]}"',
            f'lang="{loc["html_lang"]}"',
        ]
        if loc["code"] == current["code"]:
            attrs.append('aria-current="page"')
        lines.append(f'      <a {" ".join(attrs)}>{html.escape(loc["label"])}</a>')
    return "\n".join(lines)


def render_json_ld(loc: dict[str, str], description: str, og_image_url: str) -> str:
    data = {
        "@context": "https://schema.org",
        "@type": "SoftwareApplication",
        "name": "yasumuOS",
        "description": description,
        "applicationCategory": "UtilitiesApplication",
        "operatingSystem": "MustardOS (muOS), Linux ARM64",
        "inLanguage": loc["html_lang"],
        "url": canonical_url(loc),
        "downloadUrl": "https://github.com/t0mg/yasumuOS/releases/latest",
        "screenshot": og_image_url,
        "license": "https://opensource.org/licenses/MIT",
        "sameAs": "https://github.com/t0mg/yasumuOS",
        "offers": {
            "@type": "Offer",
            "price": "0",
            "priceCurrency": "USD",
        },
    }
    return json.dumps(data, ensure_ascii=False, indent=2).replace("</", "<\\/")


def render_sitemap() -> str:
    alternate_lines = [
        f'    <xhtml:link rel="alternate" hreflang="{loc["hreflang"]}" href="{canonical_url(loc)}"/>'
        for loc in LOCALES
    ]
    alternate_lines.append(
        f'    <xhtml:link rel="alternate" hreflang="x-default" href="{BASE_URL}"/>'
    )
    alternates_block = "\n".join(alternate_lines)

    url_blocks = [
        f"  <url>\n    <loc>{canonical_url(loc)}</loc>\n{alternates_block}\n  </url>"
        for loc in LOCALES
    ]
    return (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"\n'
        '        xmlns:xhtml="http://www.w3.org/1999/xhtml">\n'
        + "\n".join(url_blocks)
        + "\n</urlset>\n"
    )


def build_outputs(root: Path) -> dict[Path, str]:
    src_dir = root / "scripts" / "docs"
    template = (src_dir / "template.html").read_text(encoding="utf-8")
    locales_dir = src_dir / "locales"
    docs_dir = root / "docs"

    en_strings = json.loads((locales_dir / "en.json").read_text(encoding="utf-8"))
    expected_keys = set(en_strings.keys())
    hreflang_links = render_hreflang_links()

    outputs: dict[Path, str] = {}

    for loc in LOCALES:
        raw_strings = json.loads(
            (locales_dir / f"{loc['code']}.json").read_text(encoding="utf-8")
        )
        keys = set(raw_strings.keys())
        if keys != expected_keys:
            missing = sorted(expected_keys - keys)
            extra = sorted(keys - expected_keys)
            raise SystemExit(
                f"Locale '{loc['code']}' keys mismatch: missing={missing}, extra={extra}"
            )

        images_prefix = "images/" if not loc["subdir"] else f"../images/{loc['subdir']}/"
        og_image_url = (
            f"{BASE_URL}images/launcher.png"
            if not loc["subdir"]
            else f"{BASE_URL}images/{loc['subdir']}/launcher.png"
        )

        context: dict[str, str] = {
            "locale_code": loc["code"],
            "html_lang": loc["html_lang"],
            "canonical_url": canonical_url(loc),
            "hreflang_links": hreflang_links,
            "og_locale": loc["og_locale"],
            "og_locale_alternates": render_og_locale_alternates(loc),
            "og_image_url": og_image_url,
            "json_ld": render_json_ld(loc, raw_strings["description"], og_image_url),
            "asset_prefix": "" if not loc["subdir"] else "../",
            "images_prefix": images_prefix,
            "lang_nav_links": render_lang_nav(loc),
            "analytics_page": loc["analytics_page"],
        }

        for k, v in raw_strings.items():
            if not isinstance(v, str):
                raise SystemExit(f"Locale '{loc['code']}' key '{k}' must be a string")
            context[k] = v if k.endswith("_html") else html.escape(v, quote=True)

        def replace(match: re.Match[str]) -> str:
            key = match.group(1)
            if key not in context:
                raise SystemExit(f"Unknown template placeholder: {{{{{key}}}}}")
            return context[key]

        rendered = PLACEHOLDER_RE.sub(replace, template)
        out_path = (
            docs_dir / "index.html"
            if not loc["subdir"]
            else docs_dir / loc["subdir"] / "index.html"
        )
        outputs[out_path] = rendered

    outputs[docs_dir / "sitemap.xml"] = render_sitemap()
    return outputs


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify generated docs files are up to date without writing.",
    )
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    outputs = build_outputs(root)

    if args.check:
        stale: list[str] = []
        for path, expected in outputs.items():
            rel = str(path.relative_to(root))
            if not path.exists() or path.read_text(encoding="utf-8") != expected:
                stale.append(rel)
        if stale:
            print("Generated docs files are out of date:", file=sys.stderr)
            for rel in stale:
                print(f"  - {rel}", file=sys.stderr)
            print("Run `python3 scripts/build-docs.py` to regenerate.", file=sys.stderr)
            return 1
        print(f"OK: {len(outputs)} generated docs files are up to date.")
        return 0

    for path, content in outputs.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        print(f"Generated {path.relative_to(root)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
