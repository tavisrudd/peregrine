"""Marker spellings shared by directory fixture generators and observers."""

PREVIEW_PREFIX = "OV_PREVIEW_"
IGNORED_PREFIX = "OV_IGNORED_"
SOURCE_MARKER = "OV_SOURCE_C448"


def preview_marker(index: int) -> str:
    return f"{PREVIEW_PREFIX}{index:06}"


def ignored_marker(index: int) -> str:
    return f"{IGNORED_PREFIX}{index}"
