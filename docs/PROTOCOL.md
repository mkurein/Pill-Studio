# Protocol — UART1

На рабочем стенде F103C8T FRAM отсутствует. Команду 0x02 не отправлять, прошивка возвращает ST_UNKNOWN_CMD без обращения к SPI.

Physical: USART1, PA9 TX / PA10 RX, 38400 8N1, no flow control.
Если меняешь протокол — сначала этот документ, потом код
(`Core/Inc/DataFile.h`) и константы хоста (`tools/hil.py`, `studio/`).

## Request frame

```text
CMD | ARG | ... | CRC_L | CRC_H
```

- Нет header, length, version, request_id.
- Конец кадра = тишина > `UART_TIMEOUT_MS` (20 ms, `DataFile.h`).
- Max длина `UART_BUF_SIZE` = 100 B; длиннее → ответ `OVERFLOW`.

## CRC

CRC-16/MODBUS: poly 0xA001 (reflected 0x8005), init 0xFFFF, no final XOR.
Передаётся LSB first. Проверка: CRC всего кадра вместе с CRC == 0
(`process_crc(data, len, true)` → 1). Эталон: `"123456789"` → 0x4B37.

## Response

Ответ на **каждый** кадр:

```text
ID_BU (0x01) | STATUS | PAYLOAD... | CRC_L | CRC_H
```

| STATUS | Name | Meaning |
|--------|------|---------|
| 0x00 | OK | выполнено |
| 0x01 | FAIL | выполнено, проверка не прошла (FRAM) |
| 0x02 | BAD_ARG | неверный аргумент |
| 0xE1 | BAD_CRC | CRC кадра неверен (или кадр < 3 B) |
| 0xE2 | UNKNOWN_CMD | нет такой команды |
| 0xE3 | OVERFLOW | кадр > 100 B |

## Commands

| CMD | ARG | Action | PAYLOAD |
|-----|-----|--------|---------|
| 0x01 PING | — | — | версия прошивки, ASCII |
| 0x02 FRAM | 0x00 | write `"KUREIN\0"` @ 0x0150, read back, compare | 7 B прочитанных |
| | 0x01 | probe: WREN → SR.WEL=1, WRDI → WEL=0 | SR после WREN, SR после WRDI |
| | 0x02 | 64 B pattern @ 0x7F00, verify, restore | mismatches, first idx, expected, got |
| 0x03 STATUS | — | — | 56 B `status_reply_t` (LE), см. ниже |
| 0x04 TASKS | — | — | задачи FreeRTOS, см. ниже |
| 0x05 STATS | — | — | 24 B: главный стек и счётчики, см. ниже |
| 0x0F RESET | — | ответ, затем `NVIC_SystemReset()` | — |
| 0x70 LED | 0x00 | PC13 = SET (LED off, active-low), ручной режим | — |
| | 0x01 | PC13 = RESET (LED on), ручной режим | — |
| | 0x02 | авто-мигание `LedTask` (ADR-011) | — |
| 0x71 LED_GET | — | — | ODR PC13 (0/1), mode (1 = ручной) |
| 0x7F FAULT | 0x00 | стереть запись о сбое и `wdg_missing` | — |
| | 0x01 | ответ, затем задача UART останавливается — сторож перезапускает плату | — |
| | 0x02 | ответ, затем `configASSERT(0)` | — |
| | 0x03 | ответ, затем запись по адресу 0xFFFFFFF0 (HardFault) | — |
| | 0x04 | программное прерывание PVD, как при просадке; сброса нет | — |

`status_reply_t`: `uptime_ms, reset_cause(RCC_CSR), boot_count, heartbeat,
heap_free, heap_min` (u32) · `stack_free default/led/uart` (u16, байты) ·
`rx_frames, rx_crc_err, uart_err, queue_full, fram_ok, fram_fail` (u32) ·
`led_odr, led_manual` (u8).

TASKS: `run_us` (u32, общее время, мкс) · `count` (u8, не больше 5) · `count` записей по 16 B:
`name[8]` (обрезано, без `\0` при 8 символах) · `state` (u8: 0 running, 1 ready, 2 blocked,
3 suspended, 4 deleted) · `prio` (u8) · `stack_free` (u16, байты, минимум за всё время) ·
`run_us` (u32, время задачи, мкс). Счётчики времени переполняются через ~71 мин —
доля процессора считается по разнице двух ответов. Прошивка до этой команды отвечает UNKNOWN_CMD.

STATS: `msp_free`, `msp_size` (u16, байты: нетронутая часть и размер отслеживаемой области
главного стека) · u32 с загрузки: `ctx_switches`, `irq_systick`, `irq_tick` (TIM1), `irq_usart1`,
`pvd_count`. Частота считается по разнице двух ответов.

`g_diag` (по SWD, 39 слов, `DIAG_MAGIC` 0xD1A60005): к прежним 24 словам добавлены
`fault_line` (строка сработавшего `configASSERT`, имя файла — в `fault_task`),
`rst_soft, rst_pin, rst_power, rst_wdg` (сбросы по причинам с подачи питания) и
`queue_peak` (максимум байт в `uartQueue` за загрузку), `wdg_missing` (маска задач, переставших
отмечаться: 1 defaultTask, 2 LedTask, 4 Uart1Task), `pvd_count`, `pvd_ms` (просадки ниже 2.9 В), `msp_free`, `msp_size`, `ctx_switches`,
`irq_systick`, `irq_tick`, `irq_usart1`.
Запись о сбое хранится до команды FAULT 0 или потери питания; `PREV_FAULT` печатается при каждом старте.

## Examples (hex)

| Frame | Meaning | Reply |
|-------|---------|-------|
| `70 01 E5 B0` | LED on | `01 00 00 20` |
| `70 00 24 70` | LED off | `01 00 00 20` |
| `02 00 00 D0` | FRAM test | `01 00 4B 55 52 45 49 4E 00 ..` |
| `70 01 E5 B1` | bad CRC | `01 E1 ..` |

## Сбои кадра и линии

Плата читает 8N1 38400, кадр кончается паузой ≥ 20 мс, буфер 100 B. На ошибку
кадра плата отвечает статусом (BAD_CRC, UNKNOWN_CMD, BAD_ARG, OVERFLOW), сбой
линии (чётность, скорость, BREAK) считает в `uart_err` и продолжает приём.
Все 20 случаев теста надёжности, что каждый портит и как проводить —
[../UART_TESTING.md](../UART_TESTING.md).

## Log UART (115200, TX only): USART3 PB10 на Blue Pill, USART6 PA11 на Black Pill

`BOOT fw=<ver> rst=0x<CSR> boot=<n>` → `[PREV_FAULT ...]` →
`FRAM probe=OK|FAIL sr=<WEL set>/<WEL clear> mem=FRAM|W25Q64|NOR jedec=<id>` →
`Default Task running...` → `Uart1Task started` → `Tick:<ms>` каждую 1 s,
`DIAG heap_free=.. heap_min=.. stk_free D=.. L=.. U=.. rx=.. crc_err=.. uart_err=..` каждые 5 s,
`TEST fram sub=<n> result=OK|FAIL` на cmd 0x02.
Аварии: `FAULT code=.. pc=.. lr=.. cfsr=.. [task=..]` (SAFETY.md).

На UART1 больше нет текста: `printf` → UART3, `'S'` при старте убран.

Теория таймаута кадра: [notes/README_UART.md](notes/README_UART.md).

## Сборка «суперцикл» (0.6.0)

Формат кадров тот же. Отличия значений (см. [SUPERLOOP.md](SUPERLOOP.md)):
PING заканчивается на ` superloop`; в STATUS `heap_free`/`heap_min` = 0, а
`stack_free_default` — свободно в главном стеке; в STATS `ctx_switches` — число
проходов цикла, `irq_systick` = 0; TASKS возвращает задания `uart`, `led`, `sys`
и `loop` (остаток цикла) с приоритетом 0.

## Сборка Rust + Embassy (0.6.0)

Формат кадров тот же. PING заканчивается на ` embassy`; куча 0, `stack_free_default` —
свободно в MSP; TASKS — `uart`, `led`, `sys`, `log` и `idle`; в STATS `ctx_switches` —
опросы задач, `irq_systick` и `irq_tick` = 0; FAULT 2 — `panic!`, файл `main.rs`.
Подробно — [EMBASSY.md](EMBASSY.md).
