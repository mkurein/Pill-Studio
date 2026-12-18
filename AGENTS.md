# AGENTS.md — primGPT

STM32F103C8 (Blue Pill) + FreeRTOS 10.0.1 + HAL. UART1 38400 бинарные
команды с CRC16-MODBUS, рабочая Blue Pill F103C8T без FRAM (не установлена и не планируется, проверки FRAM не запускать), UART3 115200 debug log.
RAM 20 KB (heap 2 KB), Flash 64 KB. Три сборки: `make` — FreeRTOS,
`make VARIANT=superloop` — суперцикл без FreeRTOS (`docs/SUPERLOOP.md`, ADR-022),
`make VARIANT=embassy` — Rust + Embassy из `embassy/` (`docs/EMBASSY.md`, ADR-023).
Команды протокола — `Core/Src/app.c`, задачи — `fw_rtos.c`, цикл — `fw_superloop.c`.

Вторая плата — Black Pill (STM32F411CEU6, 96 MHz, RAM 128 KB): прошивка в
соседнем репозитории `../F411CE`, протокол и `tools/hil.py` общие, лог USART6 (PA11),
SPI NOR W25Q64 вместо FRAM. Pill Studio (`studio/`) работает с обеими (ADR-016).
Различия плат: `docs/HARDWARE.md`, `docs/PINOUT.md`.

При работе с Blue Pill, SWD, Embassy или сериями PING см. [памятку стенда](BLUE_PILL_DEBUG.md).

## Read order

Человеку с нуля — `START.md` (установка, прошивка, ключи и подпись, дорога C / Rust).

1. `docs/PROJECT.md` — что и в каком состоянии
2. `docs/INDEX.md` — карта и наборы контекста под тип задачи
3. `docs/TODO.md` — текущая задача
4. Только файлы из набора контекста задачи

Не читать целиком: `Drivers/`, `Middlewares/`, `Debug/`, `docs/guides|notes|lessons/`.

## Build

```text
make -C Debug all -j8
```

Toolchain из STM32CubeIDE 1.17.0 должен быть в PATH
(VS Code: `Ctrl+Shift+B` делает это сам). `Debug/makefile` генерирует CubeIDE.

Без CubeIDE (macOS / Linux / CI): `make` в корне → `build/primGPT.elf` (ADR-013).

## Verify on hardware

`.venv/bin/python tools/hil.py test` — сборка, прошивка по SWD, ~44 проверки (включая сторож, assert, PVD, счётчики прерываний)
по UART1/UART3/SWD, exit 0 = PASS, отчёт `build/hil_report.json`.
Отладка: `hil.py log 5`, `hil.py diag`, `hil.py regs`, `hil.py gpio`.
Плата определяется по линкер-скрипту в корне (`HIL_BOARD=f103|f411` — вручную);
`hil.py probe` покажет, какой чип на ST-Link. Подробно: `docs/HIL_TESTING.md`.

## Hard rules

- CubeMX-файлы (`main.c`, `stm32f1xx_hal_msp.c`, `stm32f1xx_it.c`):
  правки только внутри `USER CODE BEGIN/END`.
- Не запускать CubeMX «Generate Code» — .ioc расходится с кодом (ADR-005).
- В задачах `vTaskDelay`, не `HAL_Delay`. Большие буферы не на стеке.
- `*FromISR` только из IRQ с приоритетом 5..15.
- Меняешь протокол → сначала `docs/PROTOCOL.md`, потом обе прошивки
  (этот репозиторий и F411CE) и `studio/src/core/proto.rs` / `sim.rs`.
- Все три сборки должны собираться (`make all3`); проверка —
  `HIL_VARIANT=superloop|embassy tools/hil.py test`. Команды протокола меняются
  в `app.c` и `embassy/src/main.rs` вместе; `embassy/` одинаковая в обоих репозиториях.
- `fram.c`, `diag.c`, `uart.c`, `crc16.c`, `tools/hil.py` одинаковы в обоих
  репозиториях (кроме `#include` HAL) — правку переносить в оба.
- Меняешь задачи / стеки / NVIC → обновить `docs/FREERTOS.md`.
- Новое архитектурное решение → ADR в `docs/DECISIONS.md`.
- Версия только через `tools/update_version.py` (источник `config/version.json`),
  затем запись в `CHANGELOG.md` — см. `VERSION_MANAGEMENT.md` (ADR-020).

## Workflow

Task → Plan (анализ, без правок) → Build (минимальная правка) →
`make` → `tools/hil.py test` на плате → `git --no-pager diff` → commit →
отметить `[x]` в `docs/TODO.md`. Одна задача — один commit.
Формат задачи: `docs/TASK_TEMPLATE.md`.
