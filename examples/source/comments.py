# Bare URLs in Python comments: https://example.com/python-docs
# A bracket link: [[https://example.com/py][python link]]
# Try t for the symbol tree and M-t to search symbols.


class Inventory:
    """Docstrings are not comments: https://example.com/not-a-comment-link"""

    def __init__(self):
        self.items = {}

    def add(self, name, count=1):
        # See https://example.com/inventory.
        self.items[name] = self.items.get(name, 0) + count

    def total(self):
        return sum(self.items.values())


def report(inv):
    for name, count in sorted(inv.items.items()):
        print(f"{name}: {count}")


if __name__ == "__main__":
    inv = Inventory()
    inv.add("bolts", 12)
    report(inv)
