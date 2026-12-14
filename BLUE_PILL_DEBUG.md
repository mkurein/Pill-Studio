# Blue Pill F103C8T на рабочем стенде

Проверено 14.12.2026 на STM32F103C8T6 с ST-Link V2, DEV_ID `0x410`.
На этой плате **нет и не будет FRAM**. Не запускайте проверки SPI-памяти.
Для F103 они отключены в прошивке, HIL и панели команд Studio.

## Как различить сбои

| Наблюдение | Что проверять |
|---|---|
| SWD теряет доступ, USART1 падает при чтении буфера TX | Сохраните PC, LR, CFSR, BFAR и ELF именно этой сборки. На стенде CFSR `0x8200` указывал на точную ошибку шины с валидным BFAR. Адрес `0x20008FB0` лежит за пределами RAM `0x20000000…0x20004FFF`. Инструкция `ldrb` в обработчике USART1 читала байт ответа. |
| После прошивки появляется PREV_FAULT с PC в RAM | Сравните обычный сброс и запуск после записи Flash. На стенде PC `0x2000003C` смещался при переносе рабочей области OpenOCD. Для F103 используем `program {путь.elf} verify; reset halt; resume`. Для остановки перед отладкой пропускаем `resume`. |
| COM5 выводит Tick, но в отчёте нет BOOT | Откройте порт до прошивки. После сброса не очищайте входной буфер. PREV_FAULT сохраняется между сбросами. Перед очисткой снимите диагностику. |
| В серии PING встречается BAD_CRC и приходит меньше 10 ответов | Проверьте метку времени последнего байта в RX и блокировку на TX. Повторите тест с длинной строкой версии. |

### Почему важен режим ожидания

На F103 с WFE наблюдались также остановки в ожидании HSERDY после сброса.
С `embassy-executor/platform-spin` на рабочей плате повторные старты, SWD и UART прошли проверку.
Причина повреждения адреса на уровне аппаратуры не установлена. Это обходное решение
увеличивает энергопотребление. Поле idle показывает время вне задач, ядро остаётся активным.
Для F411 сохранён `platform-cortex-m`. См. [ADR-024](docs/DECISIONS.md).

### Почему нельзя просто увеличить интервал PING

В тесте Studio десять запросов с паузами 30 мс без ожидания ответа.
Кадр завершается после 20 мс тишины. При 38400 бод и 8N1 ответ в 56 байт
занимает около 14,6 мс. Следующий запрос может начаться до конца передачи.
FreeRTOS вычитает из тайм-аута время с последнего прерывания RX.
Superloop тоже использует метку RX. В Embassy обычный ответ уходит через
буфер TX без ожидания flush. Перед RESET и намеренной инъекцией сбоя ждём окончания TX.

## Проверка на Windows из корня репозитория

Закройте соединения Studio и других программ с COM4, COM5 и ST-Link.
Нужны Python с pyserial, Rust, GNU Make, ARM GCC, OpenOCD и Git for Windows.
Один раз выполните `rustup target add thumbv7m-none-eabi`.
Локальный `tools/hil.json` исключён из Git. Пример для этого ПК приведён ниже.
При переносе проверьте номера COM-портов и путь к каталогу st_scripts в CubeIDE.

```json
{
  "proto_port": "COM4",
  "log_port": "COM5",
  "fram": false,
  "openocd": ["-s", "C:/путь/к/st_scripts", "-f", "interface/stlink-dap.cfg",
              "-c", "transport select dapdirect_swd", "-f", "target/stm32f1x.cfg"]
}
```

COM4 подключён к USART1 на 38400, COM5 к USART3 на 115200.
В PowerShell выполните `python tools/hil.py probe`. Проверьте `chip_matches_board = true`
и DEV_ID. Одного `ok = true` недостаточно. Пустой список serial_ports на Windows
возможен и при исправных явно настроенных COM-портах.

Следующий прогон заменяет прошивку на плате, вызывает тестовые сбросы и проверяет
сторожевой таймер. Последней остаётся FreeRTOS. При ошибке остановитесь и сохраните
лог и ELF до пересборки.

```powershell
$env:PATH = "C:\Program Files\Git\usr\bin;" + $env:PATH
$env:PILL_PORT = "COM4"
foreach ($v in "embassy", "superloop", "rtos") {
    $env:HIL_VARIANT = $v
    python tools/hil.py test
    $rc = $LASTEXITCODE
    if (Test-Path build/hil_report.json) {
        Copy-Item build/hil_report.json "build/hil_$v.json"
    }
    if ($rc) { throw "HIL failed for $v" }
    cargo test --locked --manifest-path studio/Cargo.toml hardware -- --ignored --nocapture
    if ($LASTEXITCODE) { throw "Studio UART failed for $v" }
}
$env:PILL_MAP = (Resolve-Path build/primGPT.map).Path
cargo test --locked --manifest-path studio/Cargo.toml -- --include-ignored --nocapture
```

В конце проверяйте и статус тестов, и число ответов. В старой версии
reliability_on_hardware печатал несовпадения и всё равно завершался успешно.
Теперь любое несовпадение проваливает тест. Отдельный ping_bursts_on_hardware
проверяет 10 серий по 10 ответов с корректной CRC.

Контрольный прогон на рабочем стенде дал 46/46 для Embassy, 46/46 для Superloop,
45/45 для FreeRTOS и 100/100 PING для каждой прошивки. В Studio прошли все 59 тестов
с подключённой платой и картой памяти FreeRTOS.
