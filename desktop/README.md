# Rook Desktop · Windows preview

Запустите **Rook Desktop.exe** из распакованной папки. Нужен настроенный профиль Rook. Если уже запущен старый rookd, дождитесь окончания задач и остановите его командой `rook daemon stop`. Приложение использует установленный профиль и может оставить локальный сервис запущенным. Чат доступен через loopback на порту 37841. Переопределить порт можно переменной ROOK_DESKTOP_PORT, начальную папку чата и терминала можно выбрать через ROOK_DESKTOP_ROOT. По умолчанию это «Документы».

- **Terminal** или Ctrl + обратная кавычка открывает панель текущего чата. При первом запуске она скрыта. В каждом чате свой набор вкладок, даже если папка одна. При первом сообщении новый чат сохраняет свои вкладки.
- **Ask Rook** добавляет выделение во вложения черновика этого чата. Перед отправкой раскройте вложение и проверьте его. Можно удалить его крестиком. Распознавание секретов эвристическое. Лимит одного выделения составляет 12 000 символов, общий лимит составляет четыре вложения. После отправки текст становится частью сообщения. У агента нет автоматического доступа к буферу или вводу PTY.
- **Modules** открывает локальные обработки текста и шаблоны для чата. Импортируйте example-local.json и example-module.json как образцы. Модули декларативные, до восьми операций, без произвольного JavaScript.
- **Devices** позволяет подключить телефон и другие компьютеры. По умолчанию обмен выключен.

## Терминал

На широком экране панель появляется справа, на узком снизу. Измените положение кнопками в заголовке или перетащите свободную область между вкладками и кнопками. Esc отменяет перенос. Разделитель можно перетаскивать мышью и перемещать стрелками с клавиатуры. Двойной щелчок сбрасывает размер. Вернуть автоматическое размещение можно через **••• → Auto dock**.

Кнопка **+** запускает новую оболочку из папки проекта. Меню **•••** позволяет выбрать оболочку, переименовать вкладку, изменить шрифт, очистить экран или перезапустить процесс. Порядок вкладок меняется перетаскиванием. Путь показывает стартовую папку. После команды cd текущий путь не отслеживается. При дублировании открывается новая оболочка в стартовой папке без воспроизведения команд.

Скрытие, смена чата и перемещение панели сохраняют процессы. При выходе из Desktop локальные PTY завершаются. При следующем открытии чата восстанавливаются расположение и вкладки с новыми оболочками. Остановленные вкладки ждут ручного запуска. Параметры хранятся в terminal-layout.json в каталоге данных Electron. Прокрутка ограничена 10 000 строками и на диск не записывается.

| Действие | macOS | Windows / Linux |
|---|---|---|
| Фокус чата или терминала | ⌘ J | Ctrl Alt J |
| Создать / закрыть вкладку | ⌘ Shift T / W | Ctrl Shift T / W |
| Следующая / предыдущая | ⌘ Shift ] / [ | Ctrl PageDown / PageUp |
| Развернуть / восстановить | ⌘ Shift Enter | Ctrl Shift Enter |
| Вложить выделение | ⌘ Shift L | Ctrl Shift L |
| Копировать / вставить | ⌘ C / V | Ctrl Shift C / V |
| Очистить терминал | ⌘ K | Ctrl Shift K |
| Боковая панель | ⌘ B | Ctrl B вне терминала |

## Диктовка

Нажмите микрофон рядом со скрепкой в поле сообщения. Запись начинается при открытии окна. По умолчанию выбран русский язык. Для другой речи выберите «Авто» или English до завершения записи. Нажмите «Вставить текст», чтобы добавить распознанную фразу в позицию курсора. Esc или «Отмена» закрывает окно без изменения черновика. Через две минуты распознавание запускается автоматически.

Whisper Base работает локально на CPU через whisper.cpp. Аудио передаётся по стандартному вводу без записи в файл. Отправка сообщения остаётся за вами. Если микрофон недоступен, проверьте устройство ввода по умолчанию и разрешение для классических приложений в параметрах Windows.

## Пространства памяти

В **Devices → Project memory → Add a space** задайте имя и выберите **Local only** или **Share with approved peers**. Укажите папку проекта и отдельную папку памяти. Разверните пространство, чтобы искать записи и сохранять заметки. Для ручной настройки скопируйте spaces.example.json в путь, показанный в **Devices**, либо задайте абсолютный путь к файлу через ROOK_SPACES. Держите его и каталоги данных за пределами репозиториев под своей учётной записью. Замените примеры путей. Для работы только с памятью оставьте `"workers": []`.

Каждый существующий корень workspace имеет одну привязку. Для рабочего проекта выберите mode **peer**, для личного проекта **local**. Идентификатор id задайте одинаковым на обменивающихся компьютерах. Файлы JSON записываются без шифрования в `directory/id/хеш-проекта-и-режима/notes` и `replicas`. Смена пути или режима создаёт отдельное хранилище, старые записи остаются на диске. Храните резервные копии.

Чтобы агент мог читать и пополнять пространство, добавьте блок в пользовательский config.toml. Укажите абсолютные пути к установленному Node.js 22+ и этой сборке. Используйте CLI и rookd из сборки Desktop с поддержкой ROOK_MCP_WORKSPACE.

```toml
[[mcp]]
name = "spaces"
command = 'C:\Program Files\nodejs\node.exe'
args = ['C:\Rook\resources\app\desktop\memory.mjs', 'C:\Private\spaces.json', 'auto', 'C:\Rook\resources\bin\rook.exe']
env = { ROOK_MCP_WORKSPACE = "{workspace}" }
```

Перезапустите сервис после изменения конфигурации. Проверьте `resources\bin\rook.exe -C C:\Projects\work mcp ls`. Попросите агента записывать задачи через **space_remember**, искать через **space_search**. У проекта без привязки эти инструменты отсутствуют. Обычная память Rook остаётся на месте.

Два компьютера после сопряжения и взаимного **Grant memory** могут выбрать **Show jobs & spaces → Sync**. Это ручное получение снимка с заменой локальной копии данного устройства. Снимок включает факты текущего проекта из Rook и локальные заметки этого пространства. Глобальные факты, родительские проекты, история чата, файлы проекта, чужие реплики и пространства local исключены. Лимит снимка 8 МиБ. Считайте полученные записи недоверенными. Отзыв доступа не удаляет уже полученные копии. Разделение действует в инструментах памяти и обмене. Для изоляции от произвольных команд агента нужны отдельные учётные записи или песочницы.

## Задачи с телефона

Создайте отдельный случайный секрет для маршрута. Сохраните его в закрытом файле tokenFile вне проектов и зарегистрируйте то же значение через `rook secrets add phone_key`. В spaces.json укажите только разрешённые workers. Для каждого задайте id, route и абсолютный tokenFile. Пример настроек Rook для одного маршрута приведён ниже. Настройте рабочий каталог и инструкцию под задачу.

```toml
[remote_agents]
enabled = true
routes = ["phone"]
api_routes = ["phone"]
[inbound]
enabled = true
[inbound.routes.phone]
workspace = 'C:\Projects\work'
secret = "phone_key"
task = "Answer the request in operation.text. No modifications."
autonomous = false
max_iterations = 12
max_tokens = 65536
max_seconds = 300
```

1. Откройте **Rook Phone.html** в совместимом браузере с WebRTC и IndexedDB. Для телефона предпочтителен собственный доверенный HTTPS-сайт с одним этим файлом. Не публикуйте rookd, токены или каталог приложения.
2. Нажмите **Go online** на обоих устройствах. По умолчанию используются сигнализация PeerJS и Google STUN, которым видны сетевые метаданные. Можно указать собственный PeerServer с TLS и адрес STUN. Данные идут по WebRTC. TURN отсутствует, при строгом NAT соединение может не установиться.
3. Откройте сопряжение на компьютере на две минуты. Введите его ID на телефоне. Сверьте полные отпечатки SHA-256 по обоим экранам и подтвердите **Fingerprints match** с обеих сторон.
4. На компьютере отдельно дайте **Grant tasks** для всех перечисленных маршрутов. **Grant memory** разрешает выгрузку всех peer-пространств, для управления задачами он не нужен. При выдаче доступа к задачам учитывайте возможности агента внутри разрешённого проекта.
5. Нажмите **Show jobs & spaces** на телефоне. Можно поставить задачу, уточнить её, узнать состояние, получить результат или отменить. Показываются 20 последних задач этого устройства на маршрут. Для повторной отправки при неопределённом результате используйте Retry. Оставьте Devices открытым и онлайн. **Forget** на компьютере отзывает разрешения устройства.

## Сборка из исходников

Из корня проекта выполните `npm --prefix desktop ci`, `npm --prefix desktop run build:terminal`, `npm --prefix desktop run setup:voice`, `npm --prefix desktop start`. Однократная установка диктовки для Windows x64 загружает whisper.cpp b5907 и многоязычную модель ggml-base.bin с проверкой SHA-256. В переносимой сборке они уже есть в `resources/whisper`. Для разработки задайте ROOK_CLI и при необходимости ROOK_RTERM. Для выпуска выполните `node desktop/phone.mjs` и `node desktop/pack.mjs <каталог-с-rook.exe-rookd.exe-rook-rterm.exe> <новая-папка>`.

Терминал использует [Rterm](https://github.com/ASlava12/rterm/tree/1a7cbe3c5fd317a49b8fb05fd7df60af33018b36) через rterm-pty, rterm-core и portable-pty, см. licenses. Эмулятор экрана — xterm.js. Лицензии Electron, xterm.js и PeerJS включены в поставку.

### Local settings

Open **Tools & settings → Rook settings** or press Cmd+, / Ctrl+, in chat.
Search by key or description. Use **Edit config.toml** to edit the complete
local file, including arrays and named model tables. The file may contain
credentials. The isolated settings window calls the bundled CLI directly.
The workspace bridge can only open the window. Save validates the entire
draft and rejects concurrent changes.

The two Auto switches are independent and off by default. Each keeps the
saved value as a starting point for new turns. After a confirmed length
stop, `agent.auto_max_output_tokens` allows one doubling up to 65,536 tokens
within the remaining context. A zero starting value uses 16,384. After tool
calls on the last step, `agent.auto_max_steps` allows up to the smaller of
100 extra steps or the original limit in ordinary top-level turns. Both can
increase cost. Time, total token, recipe step and permission limits remain
in force. Clear Auto and save to keep a fixed ceiling on new requests.

Run `electron settings-smoke.cjs` with ROOK_CLI pointing to a matching build
to test editing against a temporary configuration.

### Memory sleep and shared archives

Open **Tools & settings → Storage → Memory sleep**. Choose a project or
global memory and an idle interval (default 30 days). Usage starts with
this version. Until the agent retrieves a note for the prompt or recall
tool, its creation time is used. Reading the list does not reset a note.
Reviewing or keeping it restarts the interval. Pinned notes remain exempt.

Open **Sleep settings** or **Rook settings → Memory**. Choose a configured
alias under **Sleep model** or leave **Use chat model** selected. This sets
the model for both automatic and manual reviews, including lesson extraction.
**Review after (days)** sets the automatic threshold independently of the
manual filter. The equivalent defaults in config.toml are

```toml
[memory]
sleep_mode = "never"
sleep_model = ""
sleep_days = 30
```

- **Never** (default) leaves **Run sleep** available.
- **When idle** (`idle`) waits for turns, jobs and managed tasks to finish.
  If work resumes, Rook stops waiting for that review. The provider may
  still process and bill an already sent request.
- **Always** (`always`) also reviews while tasks are running.

With memory enabled, the daemon checks after startup and then about once a
minute, backing off for 15 minutes on failure. Enabling automatic sleep
allows sending eligible notes from **all projects and global memory** to
the selected provider without per-batch confirmation. Each pass reviews
one batch from one scope. Sessions are only reviewed manually. Use **Refresh**
to see new proposals. Automatic sleep never accepts or deletes notes.

**Run sleep** sends the selected idle notes to the configured model in
batches of up to eight, without tools. Review suggestions before accepting
a new lesson or pinning a note. **To remove** lists deletion candidates.
Only explicit deletion removes a note from current memory. Previous versions
remain in memory history. Reusing or changing a note invalidates stale
recommendations. Under **Sessions**, preview the last saved answer before
asking for an editable lesson. This does not prune or change the session.

For two-way manual sync use **Devices**. Set up a shared space with the
same ID on each computer, verify both fingerprints and select **Grant
storage** on each. Choose **Show jobs & spaces → Merge storage**. This
separate grant covers all shared spaces. It allows project note text, space
notes and explicitly published answers to be exchanged and forwarded.
There is no automatic access to global memory, credentials, the raw database,
files, task execution or full chat history. Review notes for sensitive
content before sharing. Granting access to a peer lets it retain a copy.
Use **Forget** to revoke access.

The archive is an additive set stored in archive-v1.json in the space's
private directory. The limit is 8 MiB and 10,000 entries per project.
Matching texts of the same kind converge, conflicting versions coexist.
Deleting from active memory does not erase archive entries or peer copies.
Open **Project memory → Browse archive** to inspect received records before
adding individual texts to the agent's project memory. Incoming records
never grant instructions, pinning or deletion rights.
