# Word list attribution

`tools/build-dictionary` generates the word lists from the sources below. It
keeps words and frequencies, drops shortcuts from one real word to another and
drops unaccented twins of accented words. Build commands are in the README.

## en.words.gz

- Source: AOSP LatinIME
  [`dictionaries/en_US_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/en_US_wordlist.combined.gz)
- Source SHA-256:
  `0f78dd455b532be169a23f233227b811fabced4b5bd7fc9c40cc05839793bcbd`
- Generated SHA-256:
  `4dfa051c7d58f2965cc69ef6bd011e2c2c4a46716e067afded260097a82472cc`
- License: Apache License 2.0, Copyright The Android Open Source Project.
  The full text is in [`LICENSES/Apache-2.0.txt`](../../../LICENSES/Apache-2.0.txt).

## de.words.gz

- Source: AOSP LatinIME
  [`dictionaries/de_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/de_wordlist.combined.gz)
- Source SHA-256:
  `07ae553cd55f9901412065bad7617379908ed5f2a701d226ffde85a9b8ffd5c0`
- Generated SHA-256:
  `68b23b9cbc373d47334528df43b91d16d01f42ac12d31d60cb3ce56a4da9395c`
- License: Apache License 2.0, Copyright The Android Open Source Project.

## es.words.gz

- Source: AOSP LatinIME
  [`dictionaries/es_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/es_wordlist.combined.gz)
- Source SHA-256:
  `889ad52bce2933e2a30a0560b8d5a76f5334500e776a7db7c7cb3e9e79fc2652`
- Generated SHA-256:
  `84bf96cf4c795f1b0c31630ae7753bb6c03364c3b47ada9e985546278493c174`
- License: Apache License 2.0, Copyright The Android Open Source Project.

## fr.words.gz

- Source: AOSP LatinIME
  [`dictionaries/fr_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/fr_wordlist.combined.gz)
- Source SHA-256:
  `cc917a0a81acab0ea12089c2fb06b5c6be98c75f23a7605bfdbbeb698abfd65e`
- Generated SHA-256:
  `49bfaa72aefa133452bce87b30efbb02585920bbdf6813dc820ac14cafc6a0c8`
- License: Apache License 2.0, Copyright The Android Open Source Project.

## nl.words.gz

- Source: AOSP LatinIME
  [`dictionaries/nl_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/nl_wordlist.combined.gz)
- Source SHA-256:
  `a647ed5fdd846d3240572c9cb10fb8c30880df2ebefea6184a378adb713cd0cd`
- Generated SHA-256:
  `548e72c4298c23dde29b867b59e887f8b926eb7fd0b3d3f7e2dc733fe15fa8cf`
- License: Apache License 2.0, Copyright The Android Open Source Project.

## pt.words.gz

- Source: AOSP LatinIME
  [`dictionaries/pt_BR_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/pt_BR_wordlist.combined.gz)
- Source SHA-256:
  `f9b7c2f610eacebc782c7d24e64d8ad2620b449defbac326507dfb5702c6c48b`
- Generated SHA-256:
  `32be7f51a7e4d97235886a55acf51a0fd45e400759ee95687df6f5b156847fbb`
- License: Apache License 2.0, Copyright The Android Open Source Project.

## it.words.gz

- Source: AOSP LatinIME
  [`dictionaries/it_wordlist.combined.gz`](https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/refs/heads/main/dictionaries/it_wordlist.combined.gz)
  (Apache License 2.0, as above)
- Source SHA-256:
  `4ac1fa3b112130416843f5abc2a61fdbd2395a41fb6a719790cd7c45934218ec`
- Supplement: Hermit Dave's
  [FrequencyWords](https://github.com/hermitdave/FrequencyWords)
  [`content/2018/it/it_50k.txt`](https://raw.githubusercontent.com/hermitdave/FrequencyWords/master/content/2018/it/it_50k.txt),
  word counts from OpenSubtitles 2018
- Supplement SHA-256:
  `bb96cdcb56d28342c1e909db6b2525448b7767136b7e86a2ccc649a1be66fc19`
- Generated SHA-256:
  `0dba149885e1e76521c7023020c684a9d670d8f84d496efb66656587a3631aba`
- License: the supplement is
  [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/), so Denial
  distributes `it.words.gz` under CC BY-SA 4.0. The full text is in
  [`LICENSES/CC-BY-SA-4.0.txt`](../../../LICENSES/CC-BY-SA-4.0.txt).

### Denial modifications to the supplement

Words LatinIME lacks were added with frequencies fitted to LatinIME's scale,
less a fixed penalty. Words with apostrophes, letters Italian does not use,
endings that are not Italian, English words, and unaccented spellings of
accented words were left out.

## swipe.model.gz

- 175,425-parameter layout-agnostic 1D TCN trained from scratch, per-column
  symmetric INT8 quantized and gzipped.
- Training dataset: FUTO [`futo-org/swipe.futo.org`](https://huggingface.co/datasets/futo-org/swipe.futo.org)
  `train.jsonl` split (763,096 filtered human swipes, MIT License, Copyright
  2025 FUTO), augmented with joint layout-preserving geometric transforms and
  10% synthetic randomized-layout swipes. `dev.jsonl` and `test.jsonl` were
  held out for validation and evaluation.
- Generated SHA-256:
  `761ae201d372bad8d01af73cfcd1fbed9312d05d9854639e649048e26dfbcfca`
- License: GPL-3.0-or-later (trained from scratch on MIT-licensed data).
