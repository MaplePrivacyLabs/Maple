#!/usr/bin/env python3
"""Share Work's font assets, Maple vectors and translations with Android."""
import json
import re
import runpy
import shutil
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
APPLE = runpy.run_path(str(HERE / "check-ios-localization.py"))
ANDROID = "{http://schemas.android.com/apk/res/android}"
ET.register_namespace("android", ANDROID)


def store(root, path):
    path.parent.mkdir(exist_ok=True, parents=True)
    ET.indent(root)
    ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)


def vector(res, source, name):
    folder = APPLE["APP"] / "Assets.xcassets" / f"{source}.imageset"
    svg, = folder.glob("*.svg")
    image = ET.parse(svg).getroot()
    x, y, w, h = map(float, image.attrib["viewBox"].split())
    scale = min(1.0, 180 / max(w, h))
    icon = ET.Element("vector", {
        ANDROID+"width": f"{w*scale:g}dp", ANDROID+"height": f"{h*scale:g}dp",
        ANDROID+"viewportWidth": str(w), ANDROID+"viewportHeight": str(h),
    })
    for element in image.iter():
        if element.tag.endswith("}g"):
            shift = re.fullmatch(r"translate\(([\d.-]+),\s*([\d.-]+)\)", element.attrib["transform"])
            x -= float(shift[1])
            y -= float(shift[2])
    group = ET.SubElement(icon, "group", {
        ANDROID+"translateX": str(-x), ANDROID+"translateY": str(-y),
    })
    for path in image.findall(".//{*}path"):
        ET.SubElement(group, "path", {
            ANDROID+"fillColor": "#FF9771", ANDROID+"pathData": path.attrib["d"],
            ANDROID+"fillType": "evenOdd" if path.get("fill-rule") == "evenodd" else "nonZero",
        })
    store(icon, res / f"drawable/{name}.xml")


def mobile(text, language):
    if text.startswith(("Couldn’t access the Keychain", "Zugriff auf den Schlüsselbund",
                        "No se pudo acceder al llavero", "이 iPhone의 키체인")):
        return {
            "en": "Couldn’t access secure storage on this phone.",
            "es": "No se pudo acceder al almacenamiento seguro de este teléfono.",
            "de": "Zugriff auf den sicheren Gerätespeicher fehlgeschlagen.",
            "ko": "이 휴대전화의 보안 저장소에 접근하지 못했어요.",
        }[language]
    return text.replace("iPhone", {
        "en": "phone", "es": "teléfono", "de": "Gerät", "ko": "휴대전화",
    }[language])


def resources(folder):
    res = folder / "res"
    fonts = res / "font"
    fonts.mkdir(exist_ok=True, parents=True)
    for font in ("Array-Regular.otf", "Manrope-Medium.ttf", "Manrope-SemiBold.ttf",
                 "GeistMono-Regular.ttf"):
        shutil.copyfile(ROOT/"app/assets/fonts"/font, fonts/font.lower().replace("-", "_"))
    vector(res, "MapleMark", "maple_mark")
    vector(res, "MapleWordmark", "maple_wordmark")

    keys = sorted(APPLE["table"]("en", "Localizable"))
    for lang in APPLE["LANGUAGES"]:
        catalog = APPLE["table"](lang, "Localizable")
        if sorted(catalog) != keys:
            raise SystemExit(f"Incomplete translations for {lang}")
        values = ET.Element("resources")
        for i, key in enumerate(keys):
            # Keep the shared placeholder sequence intact. The renderer
            # interpolates display strings, never reparses an argument.
            message = mobile(catalog[key], lang)
            if APPLE["SLOT"].findall(message) != APPLE["SLOT"].findall(key):
                raise SystemExit(f"{lang}: placeholders changed for {key}")
            entry = ET.SubElement(values, "string", name=f"work_{i}", formatted="false")
            entry.text = json.dumps(message, ensure_ascii=False)
        store(values, res / ("values" if lang == "en" else f"values-{lang}") / "work.xml")

    lookup = folder / "kotlin/WorkStrings.kt"
    lookup.parent.mkdir(exist_ok=True, parents=True)
    with lookup.open("w", encoding="utf-8") as out:
        out.write("package cloud.opensecret.maple.work\n\n")
        out.write("internal fun workString(key: String): Int = when (key) {\n")
        for i, key in enumerate(keys):
            literal = json.dumps(mobile(key, "en"), ensure_ascii=False).replace("$", "\\$")
            out.write(f"    {literal} -> R.string.work_{i}\n")
        out.write("    else -> 0\n}\n")


if __name__ == "__main__":
    resources(Path(sys.argv[1]))
