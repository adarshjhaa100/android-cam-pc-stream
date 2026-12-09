# Third-party sources

`rawdrawandroid` and its `rawdraw` submodule are **not committed**. They are
fetched by `build_app.sh` into `android/third_party/rawdrawandroid/` when that
directory is missing or incomplete (the directory is gitignored).

Pinned revisions:

- `rawdrawandroid` <https://github.com/cnlohr/rawdrawandroid>
  - commit `2220ef460442dece9bc85ec57e79b9ca103cbd8e`
  - MIT / NewBSD
- `rawdraw` <https://github.com/cntools/rawdraw>
  - pinned by the rawdrawandroid submodule (`94cdc3159874c68ddaee3498cd20f6adb1c5fe45`)
  - MIT / NewBSD

`build_app.sh` is the only supported way to populate this directory. Do not
edit files inside it; they are upstream and will be replaced on a fresh
checkout.
