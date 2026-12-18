# Третья сборка: Rust + Embassy

`make VARIANT=embassy` собирает прошивку на Rust из папки `embassy/` и кладёт ELF
рядом с C-сборками: `build/embassy/primGPT.elf` (Blue Pill) или
`build/embassy/primGPT_F411.elf` (Black Pill). В этом репозитории плату выбирает фича cargo: `f103` или `f411` (ADR-023).

Протокол, лог, `g_diag` и проверки `tools/hil.py` те же, что у FreeRTOS и суперцикла.
Pill Studio работает с ней без настройки: вид прошивки она узнаёт по PING.

## Сборка и проверка

```text
rustup target add thumbv7m-none-eabi      # Blue Pill, Cortex-M3
rustup target add thumbv7em-none-eabihf   # Black Pill, Cortex-M4F
make VARIANT=embassy                      # cargo build --release + копия ELF в build/embassy/
make all3                                 # FreeRTOS, суперцикл и Embassy
HIL_VARIANT=embassy .venv/bin/python tools/hil.py test
```

Прошивка идёт тем же OpenOCD, что и для C (`hil.py flash`, кнопка в студии); probe-rs не нужен.

## Размеры (release, opt-level "s", LTO)

| Плата | Flash | RAM статика | Стек (MSP, следим за 2 КБ) |
|-------|-------|-------------|------------------------------|
| Blue Pill F103 | 27,7 КБ из 64 | 3,0 КБ из 20 | до 1,1 КБ |
| Black Pill F411 | 30,8 КБ из 512 | 7,3 КБ из 128 (буфер сектора NOR 4 КБ) | 1,1 КБ |

Для сравнения C-сборки Blue Pill: FreeRTOS 28,7 КБ Flash / 9,8 КБ RAM, суперцикл 19,5 / 3,2.

## Как устроена

Один исполнитель (`embassy-executor`, thread mode), четыре async-задачи:

| Задача | Что делает | Сторож |
|--------|-----------|--------|
| `uart` | `BufferedUart` USART1 38400 (байты копит прерывание, буфер 256 Б); `with_timeout(20 мс)` — конец кадра; ответ | бит 4, не реже 2 раз в секунду |
| `led` | PC13 раз в `LED_TOGGLE_MS` (`embassy/src/tunables.rs`, 1000 мс), ручной режим по команде 0x70 | бит 2 |
| `sys` (это `main`) | раз в секунду heartbeat, проверка сторожа, `Tick`, раз в 5 с `DIAG` и `EXEC` | бит 1 |
| `log` | забирает строки из канала (`Pipe` 1 КБ) и шлёт в USART3 / USART6 по DMA | — |

Лог не блокирует задачи: `log!` кладёт строку в канал и сразу возвращается (если канал
полон, остаток строки теряется). Поэтому самый долгий раунд опроса — меньше 1 мс.

Нет кучи, нет SysTick, нет тика HAL 1 кГц: время ведёт `embassy-time` на будильниках TIM2.
У задач нет своих стеков — их состояние лежит в статической памяти, стек один (MSP).

## Отличия значений в ответах

| Где | FreeRTOS | Embassy |
|-----|----------|---------|
| PING | `<версия> <дата>` | `<версия> <дата> embassy` |
| STATUS `heap_free/heap_min` | куча FreeRTOS | 0 |
| STATUS `stack_free_default` | defaultTask | свободно в MSP; `led`/`uart` = 0 |
| TASKS | Вместо FreeRTOS | `uart`, `led`, `sys`, `log` и `idle` (время вне опроса задач), приоритет 0 |
| STATS `ctx_switches` | переключения задач | опросы задач |
| STATS `irq_systick`, `irq_tick` | ~1000/с | 0 и 0 |
| `g_diag.fw_kind` | 0 | 2 |
| `g_diag.loop_*` | 0 | раунды опроса: число, последний и самый долгий, мкс |
| `g_diag.job_max_us` | 0 | самый долгий опрос задач uart, led, sys, мкс |
| `g_diag.queue_peak` | пик очереди | наибольшая порция байт за одно чтение |
| assert (FAULT 2) | `app.c:<строка>` | `panic!` → `main.rs:<строка>` |

`g_diag` лежит в секции `.uninit` (cortex-m-rt её не обнуляет), раскладка слово в слово
как `diag_t` в C (46 слов), поэтому `hil.py diag` и студия читают её по SWD без изменений.
Время задач и раундов считает DWT CYCCNT в хуках `trace` исполнителя (`embassy/src/exec.rs`).

## Файлы

- `embassy/src/main.rs` — протокол (как `app.c`), задачи, лог
- `embassy/src/diag.rs` — `g_diag`, сторож, PVD, HardFault, `panic`
- `embassy/src/nor.rs` — W25Q64 только на Black Pill. На Blue Pill SPI1 и PA4–PA7 не настраиваются, команда 0x02 возвращает 0xE2, оба счётчика внешней памяти остаются нулевыми.
- `embassy/src/exec.rs` — хуки исполнителя, ответ TASKS
- `embassy/src/board.rs` — частоты и адреса регистров F103 / F411

## Проверено

- Black Pill F411: `HIL_VARIANT=embassy hil.py test` — PASS 47/47 (14.12.2026).
- Blue Pill F103 на рабочем стенде 14.12.2026 прошла 46/46 проверок без FRAM и 10 серий по 10 PING с паузой 30 мс.
- Лог USART6 / USART3 на этой сборке не проверен: к стенду не подключён адаптер лога.

### Работа через ST-Link на F103

Для F103 включён `platform-spin` (ADR-024). Ядро остаётся активным в простое.
Время `idle` в TASKS нельзя использовать для оценки энергопотребления.
Обычные ответы копируются в кольцевой буфер TX. Задача сразу продолжает приём.
Перед сбросом или инъекцией сбоя она ждёт завершения передачи.
