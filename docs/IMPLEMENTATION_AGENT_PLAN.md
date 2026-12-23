# План доведения P0/P1: контракты и открытые пункты

Исходно это была исполнимая программа из трёх рабочих пакетов — A (ingest/DNG
tiles/CR2), B (scheduler/cache/GPU residency), C (quality/benchmark/adversarial
critic) — с правилами владения файлами, графом зависимостей, порядком
интеграции и критическим проходом перед merge. Исполнение завершено, и
2026-12-09 оркестрационная часть удалена: ниже остались только долгоживущие
контракты, запреты и незакрытые пункты Definition of done.

## Общие контракты

### Immutable source и generation

```rust
struct SourceId { fingerprint: [u8; 32], frame: u32 }
struct Generation(u64);

struct TileRequest {
    source: SourceId,
    generation: Generation,
    tile: TileCoord,
    mip: u8,
    halo: u8,
    priority: Priority,
}
```

`SourceId` не меняется при exposure/WB/edit changes. `Generation` меняется при
выборе другого кадра или viewport transaction. Результат с устаревшим
generation можно освободить, но нельзя публиковать, кэшировать как текущий или
загружать в GPU.

### Byte credits

До чтения резервируются `compressed + decoded + halo + scratch + staging`
bytes. Резервирование атомарно; ошибка/cancel обязаны вернуть credit в `Drop`
guard. Оценка worker count:

\[
N=\min(N_{cpu},\lfloor B_{ram}/B_{working}\rfloor,
       N_{io},N_{staging}) .
\]

Запрещён неограниченный `spawn_blocking`; очередь должна иметь capacity и
метрику отказа admission.

### Stage keys

```text
H(source fingerprint, frame, tile, mip, edit subgraph,
  decoder ABI, shader ABI, semantic version)
```

Изменение edit graph инвалидирует только зависимые downstream stages. Cache
формат не считается совместимым только по имени файла или размеру.

## Запреты, которые остаются в силе

- Не считать eager atlas (`MAX_EAGER_ATLAS_BYTES`) production residency.
- Не освобождать GPU resource до submission fence и не делать CPU readback в
  zoom/pan path.
- Не смешивать background export с interactive queue.
- Не использовать embedded JPEG как fallback для RAW-derived frame; не объявлять
  OpcodeList supported, пока каждый opcode не имеет oracle.
- Не публиковать скорость без same-fixture/hardware сравнения, p95/p99 и
  объявленного quality tier.

## Definition of done для P0.1

Сверено с кодом 2026-12-09: `[x]` подтверждено (ссылки в отчёте синхронизации),
открытые пункты `[ ]` перечислены с пробелом.

```text
[ ] metadata-only open does not allocate full mosaic        partial: DNG metadata-only probe (`probe_dng_bytes` / `probe_dng_file` / `NativeDngDecoder::probe`) без аллокации мозаики реализован (2026-12-22); seek-based ридер без чтения файла и камерные форматы открыты
[ ] DNG visible tile independent; CR2 serial dependency documented/enforced
    partial: независимая сборка strips/tiles и serial CR2 задокументированы, viewport-first reader не реализован (A)
[x] bounded priority queues and byte credits
[x] generation stale-publish counter = 0 in stress test
[ ] GPU residency/staging works below full-frame budget     open: eager atlas (B)
[x] CPU fallback/device-loss path is observable
[x] scalar-vs-GPU tile output within declared tolerance
[ ] live telemetry contains first-present/cache/RSS/VRAM    partial: first-present/cache есть, RSS/VRAM не подтверждены (B)
[ ] cargo test/clippy/fuzz smoke green                      partial: test/clippy/doc зелёные, fuzz-харнесса нет (C)
[x] no claim of industry speed until same-fixture comparator run
```

P0.1 не включает AI, panorama, face detection или полный export. Эти функции
подключаются после того, как базовый RAW path bounded, deterministic и
photographically correct.
