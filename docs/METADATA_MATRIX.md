# Метаданные: матрица «что в какой контейнер писать безопасно»

Rust-фото-менеджер (macOS): дата съёмки, место, альбомы, рейтинг, люди. Проверено 2026-12-14 по спекам/докам/исходникам; живой прогон — §5. «XMP3 §…» = Adobe XMP Part 3 (2020).

## 0. Семь правил

1. **JPEG/PNG/TIFF/DNG — встраивать.** **RAW (CR2/CR3/NEF/ARW/ORF/PEF/RW2/RAF) — только sidecar**; структуру RAW не переписывать (XMP3 §1.1.1.1: «Do not attempt to process camera raw files with generic TIFF software»).
2. **HEIC/AVIF — не писать руками.** exiftool умеет EXIF/XMP `R/W/C` [fmt], но это перестройка `meta`+`iloc`; оригиналы Apple Photos не трогать.
3. **В XMP нет `exif:GPSLatitudeRef`/`GPSLongitudeRef`** — полушарие входит в значение `exif:GPSLatitude` (`"41,41.60N"`). Есть только `exif:GPSAltitudeRef` (0/1) [xmp].
4. **Дублировать GPS в EXIF** (GPS IFD, tag 34853): Apple Photos читает при импорте **EXIF**/QuickTime, а не XMP [osx].
5. `dc:date` не использовать для даты съёмки; канон — `exif:DateTimeOriginal` + `photoshop:DateCreated` [xmp2 §3.2].
6. `photoshop:CountryCode` **не существует** (есть `Iptc4xmpCore:CountryCode`); `photoshop:SidecarForExtension` в Adobe Part 2 (2022) **отсутствует** (exiftool его знает с CS3 — не полагаться) [xmp2], [xmp-src].
7. Коммит = temp + `rename(2)` + `fsync`, с сохранением mtime; идемпотентность — сравнение байтов до записи.

## 1. Контейнеры: где физически лежит XMP/EXIF

| Контейнер | XMP | EXIF | Писать | Ограничения | Источник |
|---|---|---|---|---|---|
| JPEG | APP1, сигнатура `http://ns.adobe.com/xap/1.0/\0` + UTF-8 пакет | APP1 `Exif\0\0` | да | порядок: Exif APP1 → XMP APP1 → APP13 → прочее; XMP/APP13 до SOF. Макс. **65502 B** в одном APP1, иначе ExtendedXMP (`xmpNote:HasExtendedXMP`, GUID+MD5) | [xmp3 §1.1.3] |
| PNG | `iTXt`, keyword `XML:com.adobe.xmp`, compression flag 0, пустые language/translated, CRC32 по type+data | `eXIf` = Exif-профиль **без** `Exif\0\0` и длины; ровно один, **до IDAT** | да | CRC обязателен; eXIf — не APP1-блок. exiftool читает XMP из PNG; для Lightroom PNG не документирован | [png-itxt], [png-exif], [xmp] |
| TIFF | tag **700** (0x02BC), type BYTE, count = длина пакета, в IFD0 | IFD0/ExifIFD (34665), GPS IFD (**34853**) | да | записи IFD сортированы по tag; offset'ы абсолютные | [xmp3 §1.1.6] |
| DNG | tag 700 | ExifIFD (предпочтительно) + GPS IFD | да, лучше exiftool; GPS в XMP — безопасно, GPS IFD — только корректным TIFF-writer'ом | Lightroom пишет XMP **в DNG**, sidecar не делает | [xmp3 §1.1.1], [lr] |
| HEIC/HEIF | item в top-level `meta`: `infe` item_type `mime`, content_type `application/rdf+xml` | item_type `Exif`; payload = 4-байтовое смещение до TIFF-заголовка (обычно 0) | exiftool (R/W/C) / libheif | адресация через `iinf`/`iloc`/`iprp`; вставка item'а сдвигает `mdat` → чинить все `iloc` base_offset | [heif-meta], [qt-src], [fmt] |
| AVIF | то же, что HEIC (AVIF = AV1 в HEIF) | то же | exiftool (R/W/C) | — | [avif], [fmt] |
| WebP | RIFF-chunk `XMP ` | chunk `EXIF` | да | ≤1 каждого; читатели вправе игнорировать все, кроме первого; чётное выравнивание | [webp], [fmt] |
| MOV | `moov/udta/XMP_` | — | осторожно | GPS: `©xyz` (ISO 6709) в `udta`; Live Photo MOV парный к HEIC по content identifier — контейнер не перестраивать | [xmp3 §1.2.4], [qt] |
| MP4 | top-level `uuid` `BE7ACFCB-97A9-42E8-9C71-999491E3AFAC` | — | exiftool | GPS: `meta`/`keys` `com.apple.quicktime.location.ISO6709` | [xmp3 §1.2.7.1], [qt] |
| RAW | — (sidecar) | не трогать | нет | см. §3 | [xmp3 §1.1.1.1], [lr] |

## 2. Данные → точные поля

| Данные | Где хранятся | Встраивать? | Sidecar? | Кто читает при импорте | Источник |
|---|---|---|---|---|---|
| Дата съёмки | EXIF `DateTimeOriginal` (+`OffsetTimeOriginal`); XMP `exif:DateTimeOriginal`, `photoshop:DateCreated` | да | да (RAW) | LR, darktable, digiKam, Immich (порядок `EXIF_DATE_TAGS`) | [xmp2 §3.2], [imm-src] |
| GPS | XMP `exif:GPSLatitude`, `exif:GPSLongitude` (строка с N/S/E/W), `exif:GPSAltitude`, `exif:GPSAltitudeRef` 0/1; EXIF GPS IFD 34853 | да, **и XMP, и EXIF** | да (RAW) | LR, darktable (GPS из LR-sidecar), Immich (`exif:GPSLatitude`), Photos (EXIF GPS / QuickTime) | [xmp], [osx], [imm-src] |
| Город/страна | `photoshop:City`, `photoshop:State`, `photoshop:Country`; `Iptc4xmpCore:Location` (sublocation), `Iptc4xmpCore:CountryCode` | да | да | LR, digiKam (XMP); Immich — **нет** | [xmp2 §3.2], [iptc], [dk] |
| Альбомы → ключевые слова | `dc:subject` (rdf:Bag, плоско) + `lr:hierarchicalSubject` (Bag, `Parent\|Child`); `digiKam:TagsList` (Seq, `Parent/Child`) | да | да | LR (оба), darktable (теги+иерархия из LR-sidecar), digiKam (`TagsList`, [dk]), Immich (`TagsList`→`HierarchicalSubject`→`Keywords`, порядок в коде), Photos (`XMP:Subject` / `XMP:TagsList`) | [xmp], [lr-kw], [dt-imp], [imm-src], [osx] |
| Рейтинг / метка | `xmp:Rating` 0–5 (−1 = rejected), `xmp:Label` (строка) | да | да | LR, darktable (ratings/color labels из LR-sidecar), Immich (`xmp:Rating`, 0→null) | [xmp], [dt-imp], [imm-src] |
| Люди | `mwg-rs:Regions` → `RegionList[]` (ns `http://www.metadataworkinggroup.com/schemas/regions/`): `Area{X,Y,W,H,Unit}`, `Name`, `Type`; Apple — `apple-fi:*` (ns `http://ns.apple.com/faceinfo/1.0/`) внутри `mwg-rs:RegionExtensions` | опционально | да | LR (mwg-rs), exiftool; Photos — нет (своя база лиц); переносимого ID лица нет — Apple-имена приватны | [mwg], [xmp-src] |

Ловушки: `exif:GPSAreaInformation` — не название места; `photoshop:DateCreated` — «дата интеллектуального содержания», не файла.

## 3. HEIC и RAW: рекомендация

**HEIC (оригиналы Apple Photos).** Не редактировать файлы внутри `.photoslibrary` — библиотека ведёт свой учёт. exiftool-правки HEIC уже дважды ломали совместимость: HDR gain map не отображался в Apple Preview при добавлении XMP (исправлено в 13.09 — «out-of-order item info entries»), motion-photo HEIC не открывался в Google Photos (13.49 — `mpvd` после `idat`) [fmt]. Схема: экспорт копии (osxphotos/`sips`) → правка копии exiftool'ом → проверка `sips -g pixelWidth`. Свой writer — только после round-trip на корпусе HEIC/AVIF и валидации `heif-info`/Preview.

**RAW.** Только sidecar: CR3 как контейнер не зашифрован — `CMT1..CMT4` читаются как обычные IFD (см. §5), риск не в шифровании, а в перестройке offset'ов [cr3]. Adobe прямо пишет, что для проприетарного raw XMP не пишется в файл, а кладётся рядом «to avoid file corruption» [lr]. exiftool фиксирует поломки от правок: DPP4 уничтожал CR3 после exiftool-правки (исправлено структурно в 11.45), Sony Imaging Edge давал проблемы с правлеными ARW, Panasonic PHOTOfunSTUDIO — RW2 [fmt]. Имя sidecar: **`IMG_1234.xmp`** (LR/C1; darktable читает его, но пишет только своё; digiKam — при опции «compatible with commercial programs»; Immich — fallback) [lr], [dt-imp], [dk], [imm]. Если рядом лежит `IMG_1234.JPG` с тем же basename — писать `IMG_1234.CR3.xmp` (darktable/digiKam/Immich по умолчанию), иначе LR-style sidecar неоднозначен. Два разных sidecar'а на один raw не держать.

## 4. Практика: идемпотентность, атомарность, mtime

- **Идемпотентность:** канонический порядок namespace/свойств, фиксированный padding (2–4 KB), не обновлять `xmp:MetadataDate`, если ничего не изменилось; перед записью сравнить сериализацию с существующей и выйти, если байт-в-байт.
- **Атомарность:** писать `<file>.tmp` в том же каталоге, `fsync`, `rename(2)` поверх, `fsync` каталога. `rename` теряет xattr/Finder-теги/hard links; если критично — копировать xattr (`fcopyfile`) или писать in place.
- **mtime:** сохранять `utimensat` (как `exiftool -P`). digiKam предупреждает: отключение обновления timestamp'ов создаёт проблемы внешним приложениям, которые детектят изменения по mtime [dk].
- **exiftool по умолчанию:** оригинал сохраняется как `*_original`; `-overwrite_original` = temp+rename (теряет xattr/hard links); `-overwrite_original_in_place` = копирование поверх (сохраняет creation date, Finder tags, xattr, hard links, но медленнее); `-P` — сохранить mtime [pod].
- **C2PA/подписи:** в таблице форматов exiftool C2PA = `R/D` (читать/удалить, подписывать нельзя) [fmt]; любая правка байтов инвалидирует манифест Content Credentials → такие файлы не трогать без явного согласия.

## 5. Что проверено на живом файле (exiftool в системе нет)

| Файл | Что сделано | Результат |
|---|---|---|
| `tests/IMG_9043.CR3` | разбор ISO-BMFF | top-level: `ftyp`(24) → `moov`(56008) → `uuid` XMP `be7acfcb…`(65560) → `uuid` `PRVW`(246360); XMP-пакет на offset 56109 содержит только `<xmp:Rating>0`; EXIF/GPS — внутри `moov/uuid 85c0b687-820f-11e0-8111-f4ce462b6a48`, боксы `CMT1..CMT4` (CMT1: 4-байтовый префикс, далее IFD0 с 13 записями, без TIFF-заголовка) |
| `fixtures/raster/heif-physical-alpha.heic` | разбор `meta` | `ftyp`=`heix`/`mif1`; `meta`(637) → `mdat`(8373); items: 2× `hvc1`, Exif/XMP item'ов нет; `iloc` base_offset 669 и 7293 (payload `mdat` начинается с 669) → вставка XMP item'а растит `meta` на Δ и сдвигает все данные: каждый base_offset += Δ |
| JPEG-копия (`cmyk-app14-profiled.jpg`) | вставлен APP1 XMP после SOI | `sips` декодирует (64×8), length=892, сигнатура+пакет читаются обратно |
| PNG-копия (`gamma-chrm-709.png`) | вставлен `iTXt` после IHDR | CRC32 пересчитан, `sips` декодирует (4×1) |
| Spotlight (`mdimport`+`mdls`) | XMP keywords/rating в JPEG/PNG | **неубедительно**: проиндексировались только FS-атрибуты, контентных полей нет — на macOS-чтение XMP не опираться |

## 6. Сложность своего writer'а (без зависимостей)

| Формат | Сложность | Что нужно |
|---|---|---|
| JPEG | низкая | скан маркеров, вставка/замена APP1, big-endian длина, порядок сегментов |
| PNG | низкая | chunk + CRC32 (таблица), вставка до IDAT, eXIf без `Exif\0\0` |
| WebP | низкая | RIFF, чётное выравнивание, ≤1 `XMP ` |
| TIFF/DNG | средняя | IFD (endianness, сортировка, абсолютные offset'ы); безопасно: скопировать IFD0 в конец файла с новым tag 700 и обновить offset в заголовке (байты 4..7), данные не двигать |
| TIFF + GPS IFD | средне-высокая | новый GPS IFD + пересчёт указателей 34853/34665; для DNG — exiftool |
| MOV/MP4 | средне-высокая | боксы, `XMP_`/`uuid`; при вставке в `moov` — патч `stco`/`co64` |
| HEIC/AVIF | высокая | `meta`/`iinf`/`infe`/`iloc`/`iprp`/`ipco`/`ipma`/`iref`, сдвиг `mdat`, патч всех `iloc`, порядок `infe`; exiftool делает это в `WriteQuickTime.pl` (`Handle_iloc` + `WriteItemInfo`) |
| RAW | — | не писать |

## 7. Источники

[xmp3]: https://github.com/adobe/XMP-Toolkit-SDK/blob/main/docs/XMPSpecificationPart3.pdf · [xmp2]: https://github.com/adobe/XMP-Toolkit-SDK/blob/main/docs/XMPSpecificationPart2.pdf · [png-itxt]: https://www.w3.org/TR/png-3/#11iTXt · [png-exif]: https://www.w3.org/TR/png-3/#eXIf · [webp]: https://developers.google.com/speed/webp/docs/riff_container#metadata · [iptc]: https://iptc.org/std/photometadata/specification/IPTC-PhotoMetadata · [avif]: https://aomediacodec.github.io/av1-avif/ · [heif-meta]: https://github.com/strukturag/libheif/blob/master/libheif/api/libheif/heif_metadata.h · [mwg]: https://web.archive.org/web/20180919181934/http://www.metadataworkinggroup.org/pdf/mwg_guidance.pdf · [cr3]: https://github.com/lclevy/canon_cr3
[xmp]: https://exiftool.org/TagNames/XMP.html · [qt]: https://exiftool.org/TagNames/QuickTime.html · [fmt]: https://exiftool.org/index.html (таблица форматов + Known Problems) · [pod]: https://exiftool.org/exiftool_pod.html · [xmp-src]: https://github.com/exiftool/exiftool/blob/master/lib/Image/ExifTool/XMP.pm#L1342 · [qt-src]: https://github.com/exiftool/exiftool/blob/master/lib/Image/ExifTool/QuickTime.pm#L9545 · [wqt]: https://github.com/exiftool/exiftool/blob/master/lib/Image/ExifTool/WriteQuickTime.pl
[lr]: https://helpx.adobe.com/lightroom-classic/desktop/organize-photos-in-lightroom-classic/metadata-basics-actions.html · [lr-kw]: https://helpx.adobe.com/lightroom-classic/desktop/organize-photos-in-lightroom-classic/keywords.html · [lr-fmt]: https://helpx.adobe.com/lightroom-classic/desktop/introduction-to-lightroom-classic/supported-file-formats.html · [dt]: https://docs.darktable.org/usermanual/5.6/en/overview/sidecar-files/sidecar/ · [dt-imp]: https://docs.darktable.org/usermanual/5.6/en/overview/sidecar-files/sidecar-import/ · [dk]: https://docs.digikam.org/en/setup_application/metadata_settings.html · [imm]: https://docs.immich.app/features/xmp-sidecars · [imm-src]: https://github.com/immich-app/immich/blob/main/server/src/services/metadata.service.ts · [osx]: https://github.com/RhetTbull/osxphotos/blob/main/osxphotos/cli/import_cli.py · [photos]: https://support.apple.com/guide/photos/phta4e5a733f/mac · [nitro]: https://support.gentlemencoders.com/forums/reply/139703/

**Photos (итог):** читает встроенные `XMP:Title/Description/Subject` и EXIF GPS/QuickTime GPSCoordinates, sidecar `.xmp` **не читает** [osx], [nitro]; звёзды 1–5 и keywords есть в UI текущей macOS [photos], но маппинга на XMP нет — рейтинг остаётся в библиотеке Photos.
