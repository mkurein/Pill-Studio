# FreeRTOS

FreeRTOS v10.0.1, CMSIS-RTOS v2 wrapper, `heap_4`, tick 1 kHz, preemption on.
Это сборка по умолчанию (`make`, CubeIDE). Та же прошивка без FreeRTOS —
`make VARIANT=superloop`, см. [SUPERLOOP.md](SUPERLOOP.md). Команды протокола
живут в `Core/Src/app.c` и общие для обеих сборок, задачи — в `Core/Src/fw_rtos.c`.
Config: `Core/Inc/FreeRTOSConfig.h`. Таблицы ниже — Blue Pill; отличия
Black Pill (репозиторий F411CE) — в конце, раздел «Black Pill».

## Tasks

| Task | Entry | Priority | Stack, B | Period | Purpose |
|------|-------|----------|----------|--------|---------|
| Uart1Task | `Uart1Task` (fw_rtos.c) | AboveNormal (25) | 1024, static | blocks on queue | UART1 frames, commands |
| defaultTask | `StartDefaultTask` → `fw_default_task` | Normal (24) | 1024, heap | 1 s / 5 s | tick log, `g_diag.heartbeat`, heap/stack diag |
| LedTask | `LedTask` (fw_rtos.c) | Normal (24) | 384, static | `LED_TOGGLE_MS` (tunables.h, 1 s) | toggle PC13 (only in auto mode, ADR-011) |
| Tmr Svc | kernel | 2 | 80 words | — | `configUSE_TIMERS=1` нужен CMSIS-RTOS2, таймеров нет |
| IDLE | kernel | 0 | 128 words | — | — |

defaultTask создаёт код CubeMX в `main()` (`osThreadNew`, стек из кучи).
LedTask и Uart1Task — `xTaskCreateStatic` в `fw_rtos_threads()`, очередь и
мьютекс — `xQueueCreateStatic` / `xSemaphoreCreateMutexStatic` (ADR-022).
Размер стека в `osThreadAttr_t.stack_size` — **в байтах**, у `xTaskCreateStatic` — в словах.

## Queues / sync

| Object | Type | Producer → Consumer |
|--------|------|---------------------|
| `uartQueue` | queue 100 x `uint8_t` | USART1 ISR → Uart1Task |
| `log_mutex` | mutex | все задачи → USART3 (`log_printf`, `printf`) |

Конец кадра: `xQueueReceive(uartQueue, .., 20 ms)` вернул timeout при
непустом буфере. Очередь создаётся **до** `uart1_start_rx()` (RX IRQ).
Semaphores, event groups, software timers: нет.

## Interrupts (NVIC, 4 bits, 0 = highest)

| IRQ | Prio | Handler → callback | FreeRTOS API |
|-----|------|--------------------|--------------|
| USART1_IRQn | 5 | `HAL_UART_IRQHandler` → `HAL_UART_RxCpltCallback` / `HAL_UART_ErrorCallback` (uart.c) | `xQueueSendFromISR` |
| TIM1_UP_IRQn | 15 | HAL timebase (`HAL_IncTick`) | нет |
| SysTick, PendSV | 15 | FreeRTOS kernel | — |
| USART3_IRQn | off | TX polling | — |

`configLIBRARY_MAX_SYSCALL_INTERRUPT_PRIORITY = 5`: любое прерывание,
вызывающее `*FromISR`, должно иметь приоритет **5..15**.

DMA: нет. Timers: TIM1 = HAL timebase (SysTick отдан FreeRTOS).

## Memory

- `configTOTAL_HEAP_SIZE` = 2 KB (heap_4, с 0.6.0; было 10 KB). Newlib heap 0x200, MSP 0x400.
- RAM (data+bss+heap+MSP) = 9 768 of 20 480 B (48 %), было 17 248. Flash 28 660 B.
- Облегчение (ADR-022): статические стеки и объекты, `configUSE_NEWLIB_REENTRANT=0`
  (−300 B на задачу; лог защищён мьютексом), таймерная задача 80 слов, очередь таймеров 2.
  `configMAX_PRIORITIES` остаётся 56 — этого требует CMSIS-RTOS2 (`osPriority*`).
- Пороги: min free heap > 1024 B ок, < 512 B риск;
  stack watermark > 256 B ок, < 128 B увеличить стек.
- Лог UART3 каждые 5 s: `HeapB`, `HeapU`, `StkB`, `StkU`
  (подробно: [notes/README_RAM_RTOS.md](notes/README_RAM_RTOS.md)).

## Hooks

`configCHECK_FOR_STACK_OVERFLOW = 2`, `configUSE_MALLOC_FAILED_HOOK = 1`.
Оба hook в `fw_rtos.c` → `diag_fault()`: запись в `g_diag` (.noinit),
строка `FAULT` в UART3 (polling), IRQ off, вечный цикл. Так же HardFault /
MemManage / BusFault / UsageFault (`DIAG_FAULT_ENTRY` в USER CODE `stm32f1xx_it.c`).

`configASSERT` → `diag_assert(__FILE__, __LINE__)`: код 8, файл в `fault_task`, строка в
`fault_line`, дальше как любой сбой (ADR-017). Раньше — молчаливый вечный цикл.

## Watchdog

IWDG от LSI, /64, reload 2500: ~4 с на F1, ~5 с на F4 (LSI неточен: до 9 с). Запускается
в `main` после `uart1_start_rx()`. Каждая задача вызывает `diag_wdg_alive(DIAG_WDG_*)` в своём
цикле; `defaultTask` раз в секунду вызывает `diag_wdg_supervise()` и сбрасывает таймер, только
если отметились все три. `Uart1Task` для этого ждёт байт не бесконечно, а по 500 мс.
Две секунды без отметки — маска пропавших пишется в `g_diag.wdg_missing`. При остановке
ядра отладчиком таймер заморожен (`DBGMCU`). Новая задача = новый бит `DIAG_WDG_*` (ADR-018).

## Main stack and interrupt counters

`diag_msp_fill()` — первая строка `main()`: последние `_Min_Stack_Size` (1 КБ) под `_estack`
заполняются меткой 0xA5A5A5A5. На MSP работают `main()` до планировщика и все прерывания;
`diag_msp_free()` считает нетронутую часть (`g_diag.msp_free`, обновляется раз в секунду).
0 Б = стек вышел за область. Счётчики: `traceTASK_SWITCHED_IN` → `ctx_switches`,
`traceTASK_INCREMENT_TICK` → `irq_systick` (оба в `FreeRTOSConfig.h`), `irq_tick` и
`irq_usart1` — в USER CODE обработчиков `stm32f*_it.c`. Новое прерывание — свой счётчик
там же. Команда STATS (0x05) отдаёт всё по UART.

## Run-time stats

`configGENERATE_RUN_TIME_STATS = 1`. Счётчик — `diag_runtime_us()`: тик HAL (TIM1, 1 кГц)
× 1000 + `TIM1->CNT` (1 МГц), отдельный таймер не нужен. Команда TASKS (0x04) отдаёт
`uxTaskGetSystemState`: состояние, приоритет, минимум свободного стека и время каждой
задачи; студия считает долю процессора между двумя ответами. В кадр помещается 5 задач
(сейчас их ровно 5: defaultTask, LedTask, Uart1Task, IDLE, Tmr Svc); шестая в ответ не попадёт.
Массив `TaskStatus_t[8]` статический (288 B RAM).

## Rules

- В задачах `vTaskDelay` / `osDelay`, **не** `HAL_Delay`.
- Большие буферы — static/global, не на стеке задачи.
- Новая задача → обновить эту таблицу и диагностику в `StartDefaultTask`.
- Задачи, очередь, хуки и приоритеты IRQ одинаковы на обеих платах: меняешь здесь —
  перенеси в F411CE и в `boards.rs` (`tasks`, `heap_total`) студии.

## Black Pill (STM32F411CE)

Та же структура: Uart1Task / defaultTask / LedTask, `uartQueue`, `log_mutex`,
хуки → `diag_fault()`, `DIAG_FAULT_ENTRY` в USER CODE `stm32f4xx_it.c`.

| | Blue Pill | Black Pill |
|---|---|---|
| FreeRTOS, порт | 10.0.1, `GCC/ARM_CM3` | 10.3.1, `GCC/ARM_CM4F` (FPU, lazy stacking) |
| defaultTask стек | 1024 B | 2048 B |
| Uart1Task / LedTask | 2048 / 512 B | 2048 / 512 B |
| `configMINIMAL_STACK_SIZE` (IDLE) | 128 слов | 400 слов |
| Tmr Svc стек | 256 слов | 800 слов |
| Heap | 10 КБ heap_4 | 10 КБ heap_4 (RAM 128 КБ — можно больше) |
| Лог | USART3 TX polling | USART6 TX polling |
| HAL timebase | TIM1_UP_IRQn, 15 | TIM1_UP_TIM10_IRQn, 15 |
| USART1_IRQn | 5 | 5 |
| RAM static | 83 % из 20 КБ | 19 % из 128 КБ |

`configLIBRARY_MAX_SYSCALL_INTERRUPT_PRIORITY = 5`, 4 бита приоритета — как на F103.
Задачи, использующие float, на F411 сохраняют регистры FPU в стеке (+~136 B на
кадр исключения): считать запас стека с этим.

### Граница кадра при непрерывном обмене

В Uart1Task 20 мс тишины отсчитываются от последнего байта по метке RX в прерывании.
Пока HAL передаёт предыдущий ответ, начало следующего кадра может уже находиться в очереди.
После извлечения байтов задача ждёт только остаток интервала и проверяет время ещё раз при тайм-ауте.
