#!/usr/bin/env python3
"""Reads and writes the appcast of Denrei for Mac (site/appcast.xml), the feed Sparkle checks
for updates. Run by mac/scripts/publish.sh and mac/scripts/release.sh.

  appcast.py newest <appcast>            the newest item's build number (nothing when none)
  appcast.py check-build <appcast> <n>   fails unless build n is above every item's
  appcast.py previous <appcast> <n>      the newest item below build n: its build, zip URL,
                                         length and signature, a line each (nothing when none)
  appcast.py add <appcast> <output> --bundle-id ID --version V --build N --url URL
             --length BYTES --signature SIG --notes FILE --release-page URL
                                         writes the appcast with a new item first

The feed lists the releases newest first, each one item: the version (CFBundleShortVersionString)
and build number (CFBundleVersion, which Sparkle compares), the minimum macOS, the release notes
(Markdown) with a link to the release's page, and the zip on GitHub Releases with its length and
EdDSA signature. The channel names the app's bundle ID.

Build numbers only grow: Sparkle offers an item only when its build number is above the running
app's, so a release with a lower one would never reach anyone. `add` refuses a build that isn't
above every item's, and a version or build already in the feed, unless it is the newest item
again, with the same zip, which it leaves as it is. Any element or attribute it doesn't write
itself fails it, so nothing in the feed is dropped unnoticed.
"""

import argparse
import email.utils
import re
import sys
import xml.etree.ElementTree as ET

SPARKLE = "http://www.andymatuschak.org/xml-namespaces/sparkle"
MINIMUM_SYSTEM_VERSION = "26.0"
CHANNEL = {
    "title": "Denrei for Mac",
    "link": "https://denrei.hsbrysk.dev/",
    "description": "Updates of Denrei for Mac",
    "language": "en",
}
ITEM_FIELDS = ["title", "pubDate", "version", "shortVersionString", "minimumSystemVersion",
               "fullReleaseNotesLink", "description"]


class Failure(Exception):
    pass


def s(tag):
    return f"{{{SPARKLE}}}{tag}"


def read(path):
    text = open(path, encoding="utf-8").read()
    try:
        root = ET.fromstring(text)
    except ET.ParseError as e:
        raise Failure(f"{path} isn't well-formed XML: {e}")
    channel = root.find("channel")
    if root.tag != "rss" or root.attrib != {"version": "2.0"} or len(root) != 1 or channel is None:
        raise Failure(f"{path} isn't an RSS 2.0 feed with one channel and nothing else")
    if channel.attrib:
        raise Failure(f"{path}: the channel has attributes this script doesn't keep")
    expected = dict(CHANNEL)
    seen = set()
    for child in channel:
        if child.tag == "item":
            continue
        if child.tag in seen or (child.tag not in expected and child.tag != s("bundleIdentifier")):
            raise Failure(f"{path}: the channel has an element this script doesn't keep, or twice: {child.tag}")
        seen.add(child.tag)
        if child.attrib or len(child):
            raise Failure(f"{path}: the channel's {child.tag} has attributes or elements in it")
        if child.tag in expected and (child.text or "") != expected[child.tag]:
            raise Failure(f"{path}: the channel's {child.tag} isn't {expected[child.tag]!r}")
    bundle = channel.findtext(s("bundleIdentifier"))
    items = [read_item(path, item) for item in channel.findall("item")]
    for field in ("version", "shortVersionString"):
        values = [i[field] for i in items]
        if len(values) != len(set(values)):
            raise Failure(f"{path}: two items have the same {field}")
    return bundle, items


def read_item(path, item):
    tags = {"title": "title", "pubDate": "pubDate", "description": "description",
            s("version"): "version", s("shortVersionString"): "shortVersionString",
            s("minimumSystemVersion"): "minimumSystemVersion",
            s("fullReleaseNotesLink"): "fullReleaseNotesLink", "enclosure": "enclosure"}
    found = {}
    if item.attrib:
        raise Failure(f"{path}: an item has attributes this script doesn't keep")
    for child in item:
        name = tags.get(child.tag)
        if name is None or name in found:
            raise Failure(f"{path}: an item has an element this script doesn't keep, or twice: {child.tag}")
        if len(child) or (child.attrib and name not in ("enclosure", "description")):
            raise Failure(f"{path}: an item's {child.tag} has attributes or elements in it")
        found[name] = child
    missing = [n for n in ITEM_FIELDS + ["enclosure"] if n not in found]
    if missing:
        raise Failure(f"{path}: an item lacks {', '.join(missing)}")
    enclosure = found["enclosure"]
    attributes = {"url", "length", "type", s("edSignature")}
    if set(enclosure.attrib) != attributes:
        raise Failure(f"{path}: an enclosure has other attributes than {sorted(attributes)}: {sorted(enclosure.attrib)}")
    description = found["description"]
    if description.attrib != {s("format"): "markdown"} or len(description):
        raise Failure(f"{path}: an item's description isn't Markdown text")
    result = {n: (found[n].text or "") for n in ITEM_FIELDS}
    result.update(url=enclosure.get("url"), length=enclosure.get("length"),
                  signature=enclosure.get(s("edSignature")), type=enclosure.get("type"))
    if not re.fullmatch(r"[0-9]+", result["version"]):
        raise Failure(f"{path}: an item's build number isn't a whole number: {result['version']!r}")
    return result


def escape(text):
    return (text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
            .replace('"', "&quot;"))


def render(bundle, items):
    lines = ['<?xml version="1.0" encoding="utf-8"?>',
             f'<rss version="2.0" xmlns:sparkle="{SPARKLE}">',
             "  <channel>"]
    for tag, value in CHANNEL.items():
        lines.append(f"    <{tag}>{escape(value)}</{tag}>")
    if bundle:
        lines.append(f"    <sparkle:bundleIdentifier>{escape(bundle)}</sparkle:bundleIdentifier>")
    for i in items:
        notes = i["description"]
        if "]]>" in notes:
            raise Failure("the release notes contain ']]>'")
        lines += [
            "    <item>",
            f"      <title>{escape(i['title'])}</title>",
            f"      <pubDate>{escape(i['pubDate'])}</pubDate>",
            f"      <sparkle:version>{escape(i['version'])}</sparkle:version>",
            f"      <sparkle:shortVersionString>{escape(i['shortVersionString'])}</sparkle:shortVersionString>",
            f"      <sparkle:minimumSystemVersion>{escape(i['minimumSystemVersion'])}</sparkle:minimumSystemVersion>",
            f"      <sparkle:fullReleaseNotesLink>{escape(i['fullReleaseNotesLink'])}</sparkle:fullReleaseNotesLink>",
            f'      <description sparkle:format="markdown"><![CDATA[{notes}]]></description>',
            f'      <enclosure url="{escape(i["url"])}" length="{escape(i["length"])}" '
            f'type="{escape(i["type"])}" sparkle:edSignature="{escape(i["signature"])}"/>',
            "    </item>",
        ]
    lines += ["  </channel>", "</rss>", ""]
    return "\n".join(lines)


def newest(items):
    return max((int(i["version"]) for i in items), default=None)


def check_build(items, build):
    top = newest(items)
    if top is not None and int(build) <= top:
        raise Failure(f"build {build} isn't above the newest build in the appcast ({top}): build "
                      "numbers only grow, or Sparkle never offers the release")


def add(args):
    bundle, items = read(args.appcast)
    if bundle and bundle != args.bundle_id:
        raise Failure(f"the appcast is for {bundle}, the app is {args.bundle_id}")
    if not re.fullmatch(r"[0-9]+", args.build):
        raise Failure(f"the build number {args.build!r} isn't a whole number")
    notes = open(args.notes, encoding="utf-8").read().strip()
    item = {
        "title": f"Denrei for Mac {args.version}",
        "pubDate": email.utils.formatdate(usegmt=True),
        "version": args.build,
        "shortVersionString": args.version,
        "minimumSystemVersion": MINIMUM_SYSTEM_VERSION,
        "fullReleaseNotesLink": args.release_page,
        "description": f"\n{notes}\n" if notes else "",
        "url": args.url, "length": args.length, "signature": args.signature,
        "type": "application/octet-stream",
    }
    same = [i for i in items if i["version"] == args.build or i["shortVersionString"] == args.version]
    for i in same:
        if (i["version"], i["shortVersionString"], i["url"], i["length"], i["signature"]) == \
                (args.build, args.version, args.url, args.length, args.signature):
            if int(i["version"]) != newest(items):
                raise Failure(f"build {args.build} ({args.version}) is in the appcast, but isn't its "
                              f"newest ({newest(items)}): only the newest release can be published again")
            print(f"the appcast already has build {args.build} ({args.version}) with this zip",
                  file=sys.stderr)
            text = open(args.appcast, encoding="utf-8").read()
            break
        raise Failure(f"the appcast already has version {i['shortVersionString']} or build "
                      f"{i['version']}, with another zip")
    else:
        check_build(items, args.build)
        text = render(args.bundle_id, [item] + items)
    ET.fromstring(text)
    with open(args.output, "w", encoding="utf-8") as f:
        f.write(text)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("newest")
    p.add_argument("appcast")
    p = sub.add_parser("check-build")
    p.add_argument("appcast")
    p.add_argument("build")
    p = sub.add_parser("previous")
    p.add_argument("appcast")
    p.add_argument("build")
    p = sub.add_parser("add")
    p.add_argument("appcast")
    p.add_argument("output")
    for name in ("bundle-id", "version", "build", "url", "length", "signature", "notes",
                 "release-page"):
        p.add_argument(f"--{name}", required=True)
    args = parser.parse_args()
    try:
        if args.command == "newest":
            top = newest(read(args.appcast)[1])
            if top is not None:
                print(top)
        elif args.command == "check-build":
            if not re.fullmatch(r"[0-9]+", args.build):
                raise Failure(f"the build number {args.build!r} isn't a whole number")
            check_build(read(args.appcast)[1], args.build)
        elif args.command == "previous":
            below = [i for i in read(args.appcast)[1] if int(i["version"]) < int(args.build)]
            if below:
                top = max(below, key=lambda i: int(i["version"]))
                print(top["version"], top["url"], top["length"], top["signature"], sep="\n")
        else:
            add(args)
    except (Failure, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
