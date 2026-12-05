# Test fixtures

The RAR files in this folder are copied byte for byte from the `data/` folder of the `unrar` crate
0.5.8 (https://github.com/muja/unrar.rs): `rar4.rar` = `version.rar`, `rar5.rar` = `solid.rar`,
`rar4-crypted.rar` = `crypted.rar`, `rar5-crypted-headers.rar` = `comment-hpw-password.rar`,
`archive.part1.rar` (first volume of a set whose second volume is missing).

Copyright (c) Danyel Bayraktar, vjoki and the unrar.rs contributors.
Licensed under MIT OR Apache-2.0; used here under the MIT license:

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.

## multipart/ (not present yet)

`tests/extract.rs::multi_part_rar_sets_extract_through_the_post_processor` runs only when a
`multipart/` folder exists. Every RAR set in it must have at least two volumes, contain a file
`payload.bin`, and open with no password or the password `right`. Planned sets (made with `rar`):
RAR5 and RAR4 `.partN.rar`, old `.rar`/`.r00` naming (`-vn`), and one encrypted 3-part set
(`-hp right`). Note: RAR 7 can no longer create RAR4 (`-ma4`); RAR4 sets need RAR 6.x.
