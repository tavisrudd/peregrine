# Markdown literals and links

This file shows how Markdown text is kept as typed. Try `j` and `k` to move,
`t` for the outline tree, and click or press `RET` on a link.

## Code spans

Inline code shows as typed in the code face, its backticks hidden unless the
theme shows markers: `*not bold*`,
`[[not a link]]`, `$not math$` and `/not/italic/`.

A span with a bare URL stays plain: `https://example.com/inside-code`.

List items show them the same way:

- Run `git status --short` first.
- The pattern `[a-z]*_[0-9]+` has stars and an underscore.
- A table cell can hold code, as below.

| Command          | Meaning                     |
|------------------|-----------------------------|
| `ls -la`         | List all files              |
| `*.rs`           | Every Rust file             |
| `a \| b`         | A literal pipe in code      |
| a \| b           | A literal pipe in prose     |

## Escapes

A backslash escape shows the character without the backslash: \*literal stars\*,
\$5 and \$10, \[not a link\], \_underscores\_ and 2 \* 3.

## Lines that stay literal

These lines look like Org syntax, but in Markdown they are prose:

#+TITLE: this is not a title

:NOT_A_DRAWER:

: not a fixed-width line

| x |

## Bare URLs and links

A bare URL is linked in prose: see https://example.com/docs/guide for details,
or (https://example.com/in-parens). A trailing period ends the link:
https://example.org/page.

A Markdown link to the web: [the example site](https://example.com/site).
A link to a local heading: [jump to escapes](#escapes).
A link to a sibling file: [the startup example](../startup/overview.org).
A link made only of dots stays plain: [dots](..) and `...`.

## Repeated heading

First body.

## Repeated heading

Second body. GitHub anchors are `repeated-heading` and `repeated-heading-1`:
[first](#repeated-heading) and [second](#repeated-heading-1).

## Fenced code

```org
* This looks like an Org heading
#+begin_src sh
echo "but it is literal"
#+end_src
```

```rust
fn main() {
    println!("https://example.com/not-linked-in-a-fence");
}
```

## Front matter and quotes

> A block quote with `code` and a link to [the example site](https://example.com).
>
> | a | b |
> |---|---|
> | 1 | 2 |
