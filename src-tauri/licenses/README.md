# Licence texts for packages that ship none

`scripts/third-party-notices.mjs` writes `src-tauri/THIRD-PARTY-NOTICES.txt`
from the licence files that the packages in `Cargo.lock` and in `node_modules`
carry in their archives. This folder stands in where an archive has none, and
for the fonts:

- `overrides.json` names, for each Rust package whose archive has no licence
  file, the texts here that stand in, and why.
- `frontend.json` names the npm packages whose code is compiled into the
  window.
- `crates/`, `standard/`, `fonts/` hold the texts.

The test in `src-tauri/tests/notices.rs` fails when `Cargo.lock` gains or loses
a package and the notices do not list it.

## Where the texts come from

Every file is a verbatim copy. SHA-256 of each:

| File | Source | SHA-256 |
| --- | --- | --- |
| `crates/alloc-stdlib-0.2.4-LICENSE` | `LICENSE` of dropbox/rust-alloc-no-stdlib at the tag `0.2.4` (fetched 2026-12-30) | `c0c56f26d9c051cac4d200c34c84e7ae9aaa853e01a982a1df08b09931e518ae` |
| `crates/convert-case-LICENSE` | `LICENSE` in the crate archive of convert_case 0.10.0 | `aed7b1758e35afa0cd0fde059d61950747ca11cd0e5e169cb21c11608daed772` |
| `crates/dlopen2-LICENSE` | `LICENSE` of OpenByteDev/dlopen2, default branch (fetched 2026-12-30; the file last changed in 2022) | `39fa265207450e77c62e90c5594a06c085b655d8374c7ced4bf7894b6bd95dd2` |
| `crates/objc2-LICENSE.md` | `LICENSE.md` of madsmtm/objc2 at the tag `objc2-0.6.4` | `7f976f7e9cb2d87df7230606feb932c3f21ac0e664045a775b600046ff850c54` |
| `crates/phf-LICENSE` | `LICENSE` of rust-phf/rust-phf at the tags `v0.10.1` and `v0.8.0` (the same file) | `d8870d5e2ab20fc50915b711c5aa7588131c9abcc1bcb980da1efd7486522a46` |
| `crates/selectors-MPL-2.0.txt` | `LICENSE` in the crate archive of cssparser 0.36.0 (the Mozilla Public License 2.0) | `fab3dd6bdab226f1c08630b1dd917e11fcb4ec5e1e020e2c16f83a0a13863e85` |
| `crates/webview2-com-LICENSE` | `LICENSE` of wravery/webview2-rs, default branch (fetched 2026-12-30) | `0dcf41516e608bbcb6cdc5229feb7b86fe4a643b85e7df251133c93408fdac73` |
| `standard/Apache-2.0.txt` | `LICENSE-APACHE` in the crate archive of anyhow 1.0.102 (the text published by the Apache Software Foundation) | `62c7a1e35f56406896d7aa7ca52d0cc0d272ac022b5d2796e7d6905db8a3636a` |
| `standard/MIT.txt` | The body of the MIT license, from `LICENSE` in the crate archive of phf 0.13.1, without its copyright line | `638da3722c9e102ccd8011d82f61ae3b611174e4a0f8da185c582df137b60a8c` |
| `fonts/OFL-1.1.txt` | The SIL Open Font License 1.1 from openfontlicense.org; the script puts the copyright line of each font's name table above it | `ebc109078c06f79af74cf2b27454c262830d12a65749f0e2bf25d1ac1db7a02a` |

## Rust packages that get a text from here

59 of the 572 packages in `Cargo.lock` have no licence file in their archive:

- 21 are named in `overrides.json` and get a text from `crates/`.
- 38 declare the Apache License 2.0 as one of their licences. The notices say
  so and print `standard/Apache-2.0.txt` for them. That licence asks for a
  copy of its text and nothing else.

When a new package without a licence text arrives, the script stops and names
it. Add it to `overrides.json` with a text from its project, or let it use the
Apache License 2.0 when it declares that.

## The fonts

`@lkmc/system7-ui` is in the public domain, but its two fonts are not: Sysfont
by Alina Sava and Geneva 9.1 by Kelsey Higham, both under the SIL Open Font
License 1.1. That licence asks for the copyright notice and the licence to
travel along. The script reads the copyright line from the name table of each
font file, so a new font version is right by itself; it stops when a font names
another licence.

## Regenerating

```bash
cargo fetch --locked     # every package of Cargo.lock, for every system
npm ci
node scripts/third-party-notices.mjs           # write the notices
node scripts/third-party-notices.mjs --check   # exit 1 when they are out of date
```

`RUST-STANDARD-LIBRARY-COPYRIGHT.html` is a copy of `COPYRIGHT-library.html`
of the `rustc` on the path. A new toolchain brings a new copy.

To check which npm packages the window really contains, build it with source
maps once; the script then compares them with `frontend.json` and stops when
one is missing:

```bash
npx vite build --sourcemap
node scripts/third-party-notices.mjs
```
