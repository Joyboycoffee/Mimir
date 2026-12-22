"""Numbers in a Hindi answer as English words, which is how the user wants to hear them: "25.9" -> "twenty five point
nine". Kokoro's Hindi pronunciation says digits in Hindi and leaves the point out, but says English words right.
"""

import re

from num2words import num2words

HINDI_DIGITS = str.maketrans("०१२३४५६७८९", "0123456789")
LETTER = "\\w\u0900-\u097f"
NUMBER = re.compile(
    r"(?P<hour>\d{1,2}):(?P<minute>\d{2})(?!\d)"
    r"|(?P<whole>\d{1,3}(?:,\d{2,3})+(?!\d)|\d+)(?P<parts>(?:\.\d+)*)"
    f"(?P<ordinal>(?:वां|वाँ|वीं|वें|st|nd|rd|th)(?![{LETTER}]))?"
)


def _words(number, **kind) -> str:
    return num2words(number, **kind).replace(",", "").replace("-", " ")


def _digits(digits: str) -> str:
    return " ".join(_words(int(d)) for d in digits)


def _said(m: re.Match) -> str:
    if m["hour"]:
        said, minute = _words(int(m["hour"])), int(m["minute"])
        if minute:
            said += (" oh " if minute < 10 else " ") + _words(minute)
        return f" {said} "
    whole = m["whole"].replace(",", "")
    n = int(whole)
    if len(whole) >= 10 or (len(whole) > 1 and whole[0] == "0"):
        said = _digits(whole)  # a phone number, a PIN
    elif m["ordinal"]:
        said = _words(n, to="ordinal")
    elif len(m["whole"]) == 4 and not m["parts"] and (1100 <= n < 2000 or 2010 <= n < 2100):
        said = _words(n, to="year")
    else:
        said = _words(n, lang="en_IN")  # lakh and crore
    for part in m["parts"].split(".")[1:]:
        said += " point " + _digits(part)
    return f" {said} "


def english_numbers(text: str) -> str:
    text = text.translate(HINDI_DIGITS).replace("\u2212", "-")
    # 5-6, but not 2026-12-22
    text = re.sub(r"(?<![\d.,:-])(\d{1,4}(?:\.\d+)?)\s?-\s?(?=\d{1,4}(?:\.\d+)?(?![\d.,:-]*\d|-))", r"\1 to ", text)
    # -3, but not कोविड-19
    text = re.sub(f"(?<![{LETTER}.)-])-\\s?(?=\\d)", " minus ", text)
    text = re.sub(r"(?<=\d)/(?=\d)", " by ", text)
    text = re.sub(r"-(?=\d)", " ", text)
    return " ".join(NUMBER.sub(_said, text).split())
