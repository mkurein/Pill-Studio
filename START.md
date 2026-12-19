# START — начало работы с прошивкой

Одна страница: что поставить, как собрать и прошить первую прошивку, как создать ключи и
подписать выпуск, где их хранить, и дорога для правки и отладки кода на C и на Rust.
Пример для macOS (Apple Silicon); для Windows — [docs/guides/QUICKSTART.md](docs/guides/QUICKSTART.md).

## 0. Что нужно

| Что | Зачем |
|---|---|
| Blue Pill (STM32F103C8T6) или Black Pill (STM32F411CEU6) | плата |
| ST-Link V2 (SWDIO, SWCLK, GND, 3.3 В) | прошивка и отладка по SWD |
| USB-UART на 3.3 В (PA9/PA10 → USART1) | команды primGPT; второй — для лога (USART3 PB10 / USART6 PA11) |
| Pill Studio из `Программ` (`studio/release/…/*.dmg`) | сборка, прошивка, отладка, правка кода, подписи |

```bash
brew install --cask gcc-arm-embedded          # arm-none-eabi-gcc
brew install openocd openssl git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh     # Rust (для Embassy и студии)
rustup target add thumbv7m-none-eabi thumbv7em-none-eabihf
python3 -m venv .venv && .venv/bin/pip install pyserial cryptography
```

`pyserial` нужен автотесту `tools/hil.py`, `cryptography` — подписчику пакетов.

## 1. Папки и репозитории

```text
~/Project/ProjectSTM/
  Pill-Studio/   студия (studio/) + прошивка Blue Pill   github.com/mkurein/Pill-Studio
  F411CE/        прошивка Black Pill                     github.com/mkurein/F411CE
```

Обе прошивки устроены одинаково: `Core/` (C), `embassy/` (Rust), `Makefile`, `tools/hil.py`.
Плата определяется по линкер-скрипту в корне. У каждого репозитория два удалённых адреса —
GitHub и Forgejo; `git push origin` отправляет в оба.

## 2. Первая сборка и прошивка

**В Pill Studio:**

1. «Обзор» → «Открыть» папку прошивки (Blue Pill — `Pill-Studio`, Black Pill — `F411CE`).
   Студия сама выберет плату; если по SWD ответит другой чип, вверху появится кнопка переключения.
2. «Вариант прошивки»: **FreeRTOS**, **Суперцикл** или **Rust · Embassy**.
   В «Путь к ELF» оставьте флажок «Определять автоматически» — ELF берётся из папки варианта.
3. «Подключить ST-Link» → «Собрать и прошить». Внизу «Flash = локальный ELF» — на плате ваша сборка.
4. «primGPT» → подключить UART1 → PING: последнее слово версии — `freertos`, `superloop` или `embassy`.

**Из терминала** (в папке прошивки):

| Вариант | Сборка | ELF (Blue / Black) |
|---|---|---|
| FreeRTOS | `make -j8` | `build/primGPT.elf` / `build/primGPT_F411.elf` |
| Суперцикл | `make -j8 VARIANT=superloop` | `build/superloop/…` |
| Rust · Embassy | `make VARIANT=embassy` | `build/embassy/…` |

```bash
make all3                                            # все три варианта должны собираться
.venv/bin/python tools/hil.py probe                  # какая плата на ST-Link
HIL_VARIANT=superloop .venv/bin/python tools/hil.py test   # сборка, прошивка и ~45 проверок, exit 0 = PASS
```

Прошивка лежит во Flash и работает после сброса и выключения питания.

## 3. Ключи подписи

Подпись — ECDSA P-256. Пара ключей создаётся один раз на издателя (вас), не на каждую прошивку.

```bash
mkdir -p ~/.pill-keys && chmod 700 ~/.pill-keys
openssl ecparam -name prime256v1 -genkey -noout -out ~/.pill-keys/signer.pem
chmod 600 ~/.pill-keys/signer.pem
openssl ec -in ~/.pill-keys/signer.pem -pubout -outform DER | tail -c 65 > ~/.pill-keys/signer.sec1
wc -c ~/.pill-keys/signer.sec1                       # должно быть 65
```

| Файл | Что это | Где хранить |
|---|---|---|
| `signer.pem` | **закрытый** ключ: им подписывают | только у вас: `~/.pill-keys/` (права 600) и резервная копия на зашифрованном носителе (USB или диск с FileVault / VeraCrypt). Никогда в Git, в прошивке, в студии, в чате или в CI |
| `signer.sec1` | **открытый** ключ, 65 байт: им проверяют | раздавать можно. Держать **отдельно от пакетов** (у проверяющего — свой экземпляр), иначе подменивший пакет подменит и ключ |

- Подписчик сам откажется работать, если `signer.pem` лежит внутри Git-репозитория.
- Ключ без пароля (подписчик читает PEM без пароля), поэтому защищают его права доступа
  и шифрование диска. Потеряли или утёк — создайте новую пару и разошлите новый `signer.sec1`;
  пакеты, подписанные старым ключом, новым ключом проверяться не будут.
- Учебные одноразовые ключи (например, из папки временных файлов) для выпусков не годятся.

## 4. Подписать выпуск правильно

Подписывают только **суперцикл** (Blue и Black Pill), собранный из **чистого** репозитория:
в манифест пишется commit, и подписчик не примет рабочую копию с незакоммиченными правками.

```bash
mkdir -p ~/Pill-packages                             # пакеты — отдельно от ключей
cd ~/Project/ProjectSTM/F411CE                       # Blue Pill: cd ~/Project/ProjectSTM/Pill-Studio
git status --short                                   # пусто
make -j8 VARIANT=superloop
python3 ../Pill-Studio/tools/sign_fw_package.py --target f411 \
    --elf build/superloop/primGPT_F411.elf \
    --private-key ~/.pill-keys/signer.pem --security-counter 1 \
    --out ~/Pill-packages/f411-$(git describe --tags --always)
```

Для Blue Pill: `--target f103 --elf build/superloop/primGPT.elf`. `--security-counter` увеличивайте
с каждым выпуском. Папка `--out` должна быть новой: в ней будут `manifest.json`, `manifest.sig`,
`firmware.bin`.

**Проверить пакет** (тем, что получит пользователь, — открытым ключом):

```bash
cd ~/Project/ProjectSTM/Pill-Studio/studio
cargo run --release -- --verify-fw-package ~/Pill-packages/f411-… \
    --trusted-key ~/.pill-keys/signer.sec1 --target stm32f411ceu6
# Verdict: GENUINE   (Blue Pill: --target stm32f103c8t6)
```

**Прошить подписанный пакет** — в студии «Подлинность ПО»: путь к пакету и к `signer.sec1` →
«Проверить пакет» → «⚡ Прошить проверенный пакет» → «НА ПЛАТЕ ПОДЛИННОЕ ПО».
Экран не нужен в обычной разработке — его можно выключить: «Настройки → Дополнительные экраны».
Подробно о трёх итогах (подлинное / ошибочное / подделка) — [FIRMWARE_TRUST_GUIDE.md](FIRMWARE_TRUST_GUIDE.md).

## 5. Дорога: правка и отладка на C

1. **Найти место.** «Правка кода» → «1 · Код»: дерево файлов и функции (⌘P — файл, ⌘⇧O — функция).
   Код C: `Core/Src/` — `app.c` (команды протокола), `fw_rtos.c` (задачи FreeRTOS),
   `fw_superloop.c` (суперцикл), `uart.c`, `diag.c`; настройки — `Core/Inc/*.h`.
   CubeMX-файлы (`main.c`, `*_msp.c`, `*_it.c`) правьте только между `USER CODE BEGIN/END`.
2. **Править** — как удобнее:
   - в студии: «✎ Править здесь», ⌘S;
   - в своём редакторе: «Открывать в: Zed ▾» (VS Code, Cursor, TextEdit, своя команда),
     двойной щелчок по строке или правая кнопка → «Открыть в …».
3. **Собрать и прошить** — «2 · Сборка и прошивка» или флажок «Автосборка и прошивка при сохранении».
   Ошибка компиляции — «Вывод сборки» на «Обзоре».
4. **Проверить поведение** — «primGPT» (команды, STATUS), «Лог UART6/UART3», «Исполнение»
   (задачи или задания цикла, загрузка, стеки), «Осциллограф».
5. **Отлаживать по SWD** — «SWD-отладка»: стоп / шаг (F10) / пуск (F5), точки останова по строке
   или функции, регистры, переменные из ELF, разбор `g_diag` после сбоя. Отладка из Cursor/VS Code —
   через тот же OpenOCD (GDB :3333), см. [docs/guides/CURSOR_BEGIN.md](docs/guides/CURSOR_BEGIN.md).
6. **Проверить на плате целиком** — `hil.py test` для своего варианта (exit 0 = PASS).
7. **Закоммитить**: одна задача — один commit; изменили протокол — сначала `docs/PROTOCOL.md`,
   потом обе прошивки (C и `embassy/`) и студию.

## 6. Дорога: правка и отладка на Rust (Embassy)

1. Код: `embassy/src/main.rs` (задачи `uart`, `led`, `sys`, `log`), `embassy/Cargo.toml`.
   Плату выбирает фича: `f103` (Blue Pill, `thumbv7m-none-eabi`) или `f411` (Black Pill, `thumbv7em-none-eabihf`).
   Папка `embassy/` одинаковая в обоих репозиториях — правку переносить в оба.
2. Подсказки Rust в Zed — `.zed/settings.json` в папке прошивки:

   ```json
   { "lsp": { "rust-analyzer": { "initialization_options": {
       "linkedProjects": ["./embassy/Cargo.toml"],
       "cargo": { "target": "thumbv7em-none-eabihf", "features": ["f411"], "allTargets": false } } } } }
   ```

   (Blue Pill: `thumbv7m-none-eabi` и `["f103"]`.)
3. В студии вариант **Rust · Embassy** → правка в студии или в редакторе (как в §5) →
   «Собрать и прошить». Сборка — `make VARIANT=embassy` (cargo release + копия ELF в `build/embassy/`),
   прошивка — тот же OpenOCD, probe-rs не нужен.
4. Проверка: PING отвечает `embassy`; «Исполнение» показывает async-задачи, опросы в секунду и
   самый долгий опрос; `HIL_VARIANT=embassy .venv/bin/python tools/hil.py test`.
5. Отладка по SWD — как для C: в ELF есть отладочная информация, точки останова и шаги работают;
   имена функций Rust длинные — ищите их через ⌘⇧O. Подробно — [docs/EMBASSY.md](docs/EMBASSY.md).

## 7. Перед выпуском

1. Все три варианта собираются: `make all3`; `hil.py test` PASS для нужных вариантов.
2. Версия студии — только `tools/update_version.py bump patch|minor`, запись в `CHANGELOG.md`
   ([VERSION_MANAGEMENT.md](VERSION_MANAGEMENT.md)), метка `vX.Y.Z`, `git push origin main --tags`.
3. Прошивка для пользователей — подписанный пакет суперцикла (§4) и открытый ключ отдельно.

## Куда дальше

| | |
|---|---|
| [CODE_EDIT_GUIDE.md](CODE_EDIT_GUIDE.md) | экран «Правка кода» подробно |
| [FIRMWARE_TRUST_GUIDE.md](FIRMWARE_TRUST_GUIDE.md) | подпись, проверка, что она доказывает |
| [studio/README.md](studio/README.md) | все экраны Pill Studio |
| [docs/HIL_TESTING.md](docs/HIL_TESTING.md) | автотест на плате |
| [docs/PROTOCOL.md](docs/PROTOCOL.md) | команды UART1 |
| [BLUE_PILL_DEBUG.md](BLUE_PILL_DEBUG.md) | стенд Blue Pill, сбои, серии PING |

## Прошивка из другой студии (PLL Studio)

PLL Studio держит мост SPI для синтезатора 8V97051 на Black Pill или Blue Pill (`~/Project/PLL-Studio/firmware/bridge/blackpill`, `…/bluepill`)
и открывает его здесь кнопкой «Открыть в Pill Studio». Вручную то же самое:

```bash
open -a "Pill Studio" --args --project ~/Project/PLL-Studio/firmware/bridge/bluepill --elf build/pll_bridge.elf
```

Папка станет активным проектом Black Pill или Blue Pill — по линкер-скрипту (SWD, без UART-протокола Pill Studio): регистры периферии,
счётчики `g_bridge`, `g_fault`. На «Обзоре» появится «Соединение плат» — схема из `wiring.json` проекта. Если Pill Studio уже открыта, параметры не доходят — выберите проект
в списке недавних.
