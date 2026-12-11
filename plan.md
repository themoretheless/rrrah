# План: поддержка RAW-форматов популярных камер

Статус: реализовано полностью, 2026-12-09. Исходные три этапа (фундамент
`sniff`/`native_router`/`camtiff` → per-format модули → интеграция) выполнены,
одноразовые шаги процесса из этого файла удалены; итоговая матрица
возможностей — что декодируется, а что отвергается типизированно — живёт в
[`docs/DECODE_FORMAT_AUDIT.md`](docs/DECODE_FORMAT_AUDIT.md) и `README.md`.

Цель (закрыта): вывести `rrrah-decode` за пределы CR3 (Canon EOS R8) и DNG/TIFF —
Canon CR2, Nikon NEF, Sony ARW, Olympus/OM System ORF, Pentax PEF, Panasonic RW2,
Fujifilm RAF.

Архитектурная база: все форматы, кроме RAF-контейнера и CR3, TIFF-подобные;
используются чистый TIFF-парсер `crates/rrrah-raw/src/dng/tiff.rs`, распаковщик
uncompressed strip/tile (`dng/uncompressed.rs`) и lossless-JPEG
(`dng/lossless_jpeg.rs`), per-format модули — `crates/rrrah-raw/src/camtiff/`.

Подтверждение в коде: `sniff` (9 тестов), `native_router` (10), модули
`camtiff/{cr2,nef,arw,orf,pef,rw2,raf}.rs` (10–27 тестов на формат),
fixture-гейты `RRRAH_*_FIXTURE` и `docs/DECODE_FORMAT_AUDIT.md`-матрица.

## Принципы (из DECODE_FORMAT_AUDIT.md)

- Никогда не подставлять embedded JPEG вместо сенсорной мозаики.
- Неподдержанное — явный типизированный результат, не молчаливая деградация.
- Никаких фейковых фикстур, выдаваемых за камерную совместимость.
- Проверяемая арифметика для offsets/counts (недоверенный ввод).
