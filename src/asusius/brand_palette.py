# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Generated from hamza-gouda1/bordeaux-gnome tokens/tokens.toml.

Regenerate with tools/sync_tuf_palette.py; do not edit the shared values here.
This module is display-free and can also be used by keyboard effects.
"""

HEX_PALETTES = {
    "dark": {
        "accent": "#9E2A47",
        "accent-text": "#F2A8BA",
        "bg-1": "#201A1D",
        "bg-2": "#2B2327",
        "bg-3": "#362C31",
        "fg-0": "#F3ECEE",
        "fg-1": "#CFC3C6",
        "gold": "#D2B88E",
        "on-accent": "#FFF5F6",
        "sidebar": "#292125"
    },
    "light": {
        "accent": "#7A1C34",
        "accent-text": "#7A1C34",
        "bg-1": "#F8F4EE",
        "bg-2": "#FDFBF7",
        "bg-3": "#E6DDCF",
        "fg-0": "#2B1A1E",
        "fg-1": "#5A454A",
        "gold": "#936E38",
        "on-accent": "#FFF7F2",
        "sidebar": "#EFE8DD"
    }
}
ACCENTS = {
    "bordeaux": "#9E2A47",
    "oxblood-noir": "#A82A3E",
    "merlot-day": "#7A1C34"
}


def rgb(value: str) -> tuple[float, float, float]:
    return tuple(int(value[i:i + 2], 16) / 255 for i in (1, 3, 5))


BURGUNDY = rgb(ACCENTS["bordeaux"])
GOLD = rgb(HEX_PALETTES["dark"]["gold"])

# Cairo drawing roles use the same token colours as the CSS surfaces.
PALETTE = {
    scheme: {"line": rgb(p["accent-text"]), "fill": rgb(p["accent"]),
             "grid": (*rgb(p["fg-0"]), 0.07 if scheme == "dark" else 0.08),
             "dim": (*rgb(p["fg-1"]), 0.75), "gold": rgb(p["gold"]),
             "point": rgb(p["on-accent"] if scheme == "dark" else p["bg-2"])}
    for scheme, p in HEX_PALETTES.items()
}
