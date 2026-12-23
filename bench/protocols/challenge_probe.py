"""Independent observation adapters. Input is a batch of integer vectors."""
from datetime import datetime, timezone
from io import BufferedWriter
import json
import sys
from zoneinfo import ZoneInfo


def traceback(margin, offset, kind, extra, encoded):
    from boltons.tbutils import ParsedException
    header = "Traceback (most recent call last):"
    lines = [header]
    if extra:
        lines.append('  File "outer.py", line 1, in caller')
        if extra == 2:
            lines.append("    call()")
    lines += ['  File "example.py", line 4, in inner', "    abcdefghijklmnopqrstuvwxyz"]
    marker = ("^", "~~^~~", "^^", "")[kind]
    if marker:
        lines.append(" " * (4 + offset) + marker)
    lines.append("ValueError: example")
    text = "\n".join(" " * margin + line for line in lines)
    obj = ParsedException.from_string(text.encode() if encoded else text)
    actual = obj.frames[-1].get("source_line_anchor") or ""
    expected = " " * offset + marker if marker else ""
    if actual != expected or obj.to_string() != "\n".join(lines):
        return f"anchor={actual!r} want={expected!r} rendered={obj.to_string()!r}"
    return "ok"


def folds(zone, day, hour, minute, fold, utc):
    from boltons import timeutils as t
    local = (t.Eastern, t.Central, t.Mountain, t.Pacific)[zone]
    ref = ZoneInfo("America/" + ("New_York", "Chicago", "Denver", "Los_Angeles")[zone])
    value = datetime(2024, *( (3, 10), (11, 3), (1, 10), (7, 10) )[day], hour, minute)

    def observe(tz):
        dt = (value.replace(tzinfo=timezone.utc).astimezone(tz) if utc
              else value.replace(tzinfo=tz, fold=fold))
        return str(dt), dt.fold, str(dt.dst()), dt.tzname()

    actual, expected = observe(local), observe(ref)
    return "ok" if actual == expected else f"{actual} want={expected}"


def streams(mode, count, glyph, rollover, distance):
    from boltons.ioutils import SpooledBytesIO, SpooledStringIO
    text = ("a", "é", "🔭", "xα")[glyph] * count
    raw = text.encode()
    if mode < 2:
        with SpooledBytesIO(max_size=1 if rollover else 4096) as stream:
            writer = BufferedWriter(stream) if mode else stream
            size = writer.write(raw)
            writer.flush()
            stream.seek(0)
            actual, expected = (size, stream.read()), (len(raw), raw)
    else:
        with SpooledStringIO(max_size=1 if rollover else 4096) as stream:
            size = stream.write(text)
            try:
                stream.seek(-distance, 1)
                result = "moved"
            except ValueError:
                result = "rejected"
            pos = len(text) - distance
            actual = (size, result, stream.tell(), stream.read())
            expected = ((len(text), "rejected", len(text), "") if pos < 0 else
                        (len(text), "moved", pos, text[pos:]))
    return "ok" if actual == expected else f"{actual!r} want={expected!r}"


if __name__ == "__main__":
    probe = {"3": traceback, "5": folds, "18": streams}[sys.argv[1]]
    for case in json.load(sys.stdin):
        try:
            result = probe(*case)
        except Exception as error:
            result = f"{type(error).__name__}: {error}"
        print(json.dumps([case, "ok", result[:480]], ensure_ascii=False))
