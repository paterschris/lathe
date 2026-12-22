# Noto fonts

Unmodified Regular faces of Noto Sans Arabic, Hebrew and Devanagari, from
<https://github.com/notofonts/notofonts.github.io> (`fonts/<family>/hinted/ttf/`),
and of Noto Sans CJK SC, from <https://github.com/notofonts/noto-cjk>
(`Sans/OTF/SimplifiedChinese/`). Noto Sans CJK SC covers Japanese kana and Korean
Hangul as well as Chinese. At 16 MB it isn't in the repository: `../fetch-cjk-font.sh`
downloads it from a pinned commit of noto-cjk and checks its SHA-256. All are licensed under the SIL Open Font License 1.1; see
[OFL.txt](OFL.txt).

The visual test scenes list them as fallback fonts so that text in these scripts renders
with the same fonts on every machine.
