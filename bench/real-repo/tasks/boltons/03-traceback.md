# Boltons task B03 — Round-trip traceback anchors

Update `ParsedException` in `boltons/tbutils.py` to preserve Python traceback anchor lines containing carets and tildes beneath source lines. Store an anchor, when present, in the parsed frame's `source_line_anchor` field with its alignment relative to the normalized traceback. Render it in `to_string()` and preserve coverage for frames without source or anchors. Keep anchors aligned when the complete pasted traceback is indented.
