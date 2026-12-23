def normalize(text):
    """Trim the text and collapse runs of whitespace into single spaces."""
    return " ".join(text.split())
