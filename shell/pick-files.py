#!/usr/bin/env python3
"""Convert typed picker JSONL to path arguments, preserving directories."""
import base64
import json
import sys

MAX_BYTES = 32 * 1024 * 1024
MAX_RECORDS = 4096
MAX_PATH_BYTES = 8 * 1024 * 1024


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON field")
        result[key] = value
    return result


def convert(data, preserve_locations=False, directory_only=False):
    if len(data) > MAX_BYTES:
        raise ValueError("picker output exceeds the byte limit")
    lines = data.splitlines()
    if not lines or len(lines) > MAX_RECORDS:
        raise ValueError("picker output needs a bounded nonempty record batch")
    paths = []
    retained = 0
    for line in lines:
        record = json.loads(line, object_pairs_hook=unique_object)
        if not isinstance(record, dict) or type(record.get("version")) is not int or record["version"] != 1:
            raise ValueError("unsupported picker record version")
        if record.get("kind") not in ("file", "directory", "location"):
            raise ValueError("unsupported picker result kind")
        if directory_only and record["kind"] != "directory":
            raise ValueError("directory jumping requires a directory result")
        encoded = record.get("path_bytes_base64")
        if not isinstance(encoded, str):
            raise ValueError("picker record lacks authoritative path bytes")
        path = base64.b64decode(encoded, validate=True)
        if not path.startswith(b"/") or b"\0" in path:
            raise ValueError("picker path must be absolute and NUL-free")
        if "path" in record:
            if not isinstance(record["path"], str) or record["path"].encode("utf-8") != path:
                raise ValueError("picker path disagrees with authoritative bytes")
        if record["kind"] == "location":
            for field in ("line", "column", "byte"):
                value = record.get(field)
                minimum = 0 if field == "byte" else 1
                if type(value) is not int or not minimum <= value < 2**64:
                    raise ValueError("invalid picker location coordinate")
            if record.get("column_unit") != "unicode-scalar":
                raise ValueError("unsupported picker column unit")
            if preserve_locations:
                path += f":{record['line']}:{record['column']}".encode("ascii")
        retained += len(path)
        if retained > MAX_PATH_BYTES:
            raise ValueError("picker arguments exceed the retained path limit")
        # Default path mode deliberately converts locations to containing files;
        # location-preserving callers append coordinates only to typed locations.
        paths.append(path)
    if directory_only and len(paths) != 1:
        raise ValueError("directory jumping requires exactly one result")
    return b"\0".join(paths) + b"\0"


def main():
    try:
        if sys.argv[1:] in ([], ["--preserve-locations"], ["--directory"]):
            preserve_locations = sys.argv[1:] == ["--preserve-locations"]
        else:
            raise ValueError("unknown decoder option")
        data = sys.stdin.buffer.read(MAX_BYTES + 1)
        result = convert(data, preserve_locations=preserve_locations,
                         directory_only=sys.argv[1:] == ["--directory"])
        sys.stdout.buffer.write(result)
        sys.stdout.buffer.flush()
    except (ValueError, UnicodeError, OSError) as error:
        print(f"pere shell: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
