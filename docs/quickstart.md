# Quickstart

From nothing to your first search in five steps. The
[README](../README.md) has the full reference for every command and flag.

## 1. Install Tesseract

LensQuery uses the system Tesseract 5 library for OCR.

```console
# Windows
winget install UB-Mannheim.TesseractOCR

# macOS
brew install tesseract

# Debian / Ubuntu
sudo apt install tesseract-ocr
```

Or skip this step and run `lq doctor --install` after step 2. It picks your
package manager, shows the command and asks before running it.

## 2. Install LensQuery

```console
cargo install lensquery
```

There are also prebuilt binaries if you don't have a Rust toolchain; see
[Install](../README.md#install). Either way you get two identical commands, `lq`
and `lensquery`. This guide uses `lq`.

## 3. Check the setup

```console
$ lq doctor
```

The first lines should name a Tesseract library it found. If they don't,
`doctor` lists every path it tried. Run `lq doctor --install`, fix the install, or point at the library
directly with `LENSQUERY_TESSERACT_LIB=/path/to/libtesseract`. See
[troubleshooting.md](troubleshooting.md).

## 4. Add your languages

English is the default. Add any other language your images contain:

```console
lq lang available croat      # find the code
lq lang add hrv              # download and verify it
lq lang list                 # confirm it is installed
```

Each extra language slows indexing down, so only add the ones you need.

## 5. Index, then search

Check the size of the job before you start:

```console
$ lq index ~/Pictures --dry-run
```

Then run the index. The first run reads every image. Later runs skip files that
haven't changed, so run it again whenever you like.

```console
$ lq index ~/Pictures --lang eng+hrv
$ lq search "invoice total"
/home/me/Pictures/receipt_march.jpg	...the [invoice total] was 42.00...
```

If you get no results, OCR probably misread the word. Try these in order:

```console
lq search "invoice" --fuzzy        # tolerates typos and misreads
lq search "nvoic" --substring      # matches part of a word
```

## Next steps

- **Keep the index current automatically:** run `lq watch ~/Screenshots`. See
  [watch.md](watch.md).
- **Open the best hit:** run `lq search "boarding pass" --open`.
- **Use it in scripts:** add `--json` to `search`, `status` or `doctor`. See
  [json-output.md](json-output.md).
- **Set your defaults once:** put languages, worker count and confidence
  threshold in `~/.lensquery/config.toml`. See
  [Configuration](../README.md#configuration).
- **If something breaks:** read [troubleshooting.md](troubleshooting.md), and
  paste the output of `lq doctor` into any bug report.
