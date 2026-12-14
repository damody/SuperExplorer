# SuperExplorer status, transfer, preview, and operation messages.

copy-items =
    { $count ->
        [one] Копіювати { $count } елемент
        [few] Копіювати { $count } елементи
        [many] Копіювати { $count } елементів
       *[other] Копіювати { $count } елементи
    }

move-items =
    { $count ->
        [one] Перемістити { $count } елемент
        [few] Перемістити { $count } елементи
        [many] Перемістити { $count } елементів
       *[other] Перемістити { $count } елементи
    }

recycle-items =
    { $count ->
        [one] Надіслати { $count } елемент до кошика
        [few] Надіслати { $count } елементи до кошика
        [many] Надіслати { $count } елементів до кошика
       *[other] Надіслати { $count } елементи до кошика
    }

permanent-delete-items =
    { $count ->
        [one] Видалити остаточно { $count } елемент
        [few] Видалити остаточно { $count } елементи
        [many] Видалити остаточно { $count } елементів
       *[other] Видалити остаточно { $count } елементи
    }

gdrive-trash-items =
    { $count ->
        [one] Перемістити { $count } елемент до кошика Google Drive
        [few] Перемістити { $count } елементи до кошика Google Drive
        [many] Перемістити { $count } елементів до кошика Google Drive
       *[other] Перемістити { $count } елементи до кошика Google Drive
    }

shortcut-items =
    { $count ->
        [one] Створити ярлик для { $count } елемента
        [few] Створити ярлик для { $count } елементів
        [many] Створити ярлик для { $count } елементів
       *[other] Створити ярлик для { $count } елемента
    }

extra-items =
    { $count ->
        [one] { $first } (ще { $count } елемент)
        [few] { $first } (ще { $count } елементи)
        [many] { $first } (ще { $count } елементів)
       *[other] { $first } (ще { $count } елементи)
    }

clipboard-source = Джерело надано системним буфером обміну

op-new-folder = Створити папку | { $path }

op-new-file = Створити файл | { $path }

op-rename = Перейменувати | { $from } → { $to }

op-chmod = Змінити права | { $path } → { $mode }

op-copy-route = { $action } | { $source } → { $destination }

op-move-route = { $action } | { $source } → { $destination }

op-recycle-route = { $action } | { $source }

op-permanent-delete-route = { $action } | { $source }

op-gdrive-trash-route = { $action } | { $source }

op-shortcut-route = { $action } | { $source }

op-preparing-copy = Підготовка копіювання

op-copying = Копіювання

op-copy-complete = Копіювання завершено

op-preparing-move = Підготовка переміщення

op-moving = Переміщення

op-move-complete = Переміщення завершено

op-preparing = Підготовка

op-processing = Обробка

op-complete = Готово

op-finalizing = Завершення

op-progress-items = { $summary } | { $phase } | Хід { $completed }/{ $total }

op-progress-bytes = { $summary } | { $phase } { $percent }% ({ $bytes } / { $total-bytes }){ $speed } | Хід { $completed }/{ $total }

op-progress-unknown = { $summary } | { $phase } { $bytes }{ $speed } | Хід { $completed }/{ $total }

op-finished = { $phase } | { $summary }

op-done = { $summary } | Готово

op-cancelled = { $summary } | Скасовано

op-failed = { $summary } | Збій: { $error }

op-partial = { $summary } | Частково: { $succeeded }/{ $total } успішно

op-cancelling = { $summary } | Скасування

op-success-route = Успішно | { $route }

op-skipped-route = Пропущено | { $route }

op-cancelled-route = Скасовано | { $route }

op-partial-status = Частково

op-failed-status = Збій

op-error-code =  | Код помилки { $code }

op-speed-prefix =  | { $speed }
op-failure-detail = { $status } | { $route } | { $operation } | { $detail }{ $native }
op-no-destination = Призначення не вказано

op-no-source = Джерело не вказано

apk-installing = Інсталяція: { $name } → { $target }

apk-installed = Інстальовано: { $name } → { $target }

apk-cancelled = Інсталяцію { $name } на { $target } скасовано

apk-timeout = Час інсталяції { $name } на { $target } минув

apk-failed = Збій інсталяції { $name } на { $target }: { $error }

apk-check-device = Перевірте з’єднання пристрою та APK, потім повторіть спробу
status-no-selection = Нічого не вибрано

status-details-unavailable = Не вдалося завантажити відомості

status-item-count =
    { $count ->
        [one] { $count } елемент
        [few] { $count } елементи
        [many] { $count } елементів
       *[other] { $count } елементи
    }

status-preview-select-one = Виберіть елемент для попереднього перегляду

status-preview-failed = Не вдалося створити попередній перегляд цього файлу

status-preview-loading = Завантаження попереднього перегляду…

status-preview-item-failed = Не вдалося завантажити елемент попереднього перегляду

status-preview-select-single = Виберіть один елемент для попереднього перегляду

status-no-transfers = У цьому сеансі немає файлових операцій

status-thumbnail-cleared = Кеш ескізів очищено

status-thumbnail-clear-partial = Не вдалося повністю очистити кеш ескізів; можна повторити, перегляд надалі працює

status-invalid-folder-name = Неприпустиме ім’я папки. Виправте й повторіть спробу.

status-name-conflict = Елемент із таким іменем уже існує.

status-context-menu-unresponsive = Контекстне меню не відповіло. Можна продовжувати роботу.

status-cannot-go-forward = Неможливо перейти вперед

status-partial-folders = Деякі папки не вдалося перелічити.

status-cannot-list-folder = Не вдалося перелічити папку.

status-cannot-cancel-disconnected = Неможливо скасувати: служба файлів не підключена.

status-cannot-cancel-operation = Не вдалося скасувати файлову операцію: { $error }

status-cannot-load-folder = Не вдалося завантажити папку. Повторіть спробу.

status-drive-free-of = вільно { $free } з { $total }

status-no-media = Немає носія

status-disconnected = Відключено

status-access-denied = Відмовлено в доступі

status-capacity-unavailable = Ємність недоступна

status-waiting-file-count = Очікування File Count…

status-file-count-limit = Залежить від File Count, тому не запущено

status-file-count-over-limit = File Count перевищив обмеження, тому не запущено

status-file-count-pending-label = Limit

transfer-upload = Надсилання до призначення

transfer-download = Завантаження з джерела

transfer-conflict-inspection = Перевірка конфліктів призначення
transfer-local-copy = Локальне копіювання
transfer-source-delete = Видалення джерела після переміщення
transfer-provider-panic = Помилка постачальника передавання
transfer-no-diagnostic = Докладну помилку не надано
transfer-cancelling = Скасування

transfer-cancel = Скасувати

status-details-view = Подання таблиці
status-icon-view = Подання піктограм
status-error = Помилка · 
status-loading = Завантаження · 
status-items-selected = { $count } елементів — вибрано: { $selected }
status-operation-progress = Операція { $completed }/{ $total } · { $name }
status-search-cancelled = Пошук скасовано · 
status-search-error = Помилка пошуку · 
status-search-fallback = Пошук (обхідний шлях файлової системи; індекс недоступний) · 
status-search-indexed = Пошук (індекс + обхідний шлях) · 
status-search-partial = Часткові результати пошуку · 
status-search-results = Результати пошуку · 
status-lock-close-cancelled = Закриття програм скасовано.
status-lock-discovery-timeout = Пошук власника блокування досяг граничного часу.
status-lock-finding = Пошук програм, які використовують вибраний елемент…
status-lock-owners-found =
    { $count ->
        [one] { $count } програма використовує вибраний елемент.
        [few] { $count } програми використовують вибраний елемент.
        [many] { $count } програм використовують вибраний елемент.
       *[other] { $count } програми використовують вибраний елемент.
    }
status-lock-partial-close = Деякі програми не закрилися. Жоден процес не було завершено примусово.
status-lock-retry-limit = Досягнуто ліміт повторних спроб. Елемент не видалено.
status-lock-retrying = Повторне видалення…
status-lock-unidentified = Windows не зміг визначити програму, яка використовує цей елемент.
transfer-cancel-operation = Скасувати файлову операцію
transfer-open-location = Відкрити розташування передавання

status-generic-item = елемент

status-operation-queue-failed = The operation could not be queued, but Explorer can continue.
status-folder-options-save-failed = Unable to save Folder Options. Check the session storage and try again.
status-bookmark-unavailable = Bookmark is no longer available.
status-bookmark-delete-window-failed = Unable to open the bookmark delete confirmation window.
status-bookmark-saved = Bookmark saved.
status-bookmark-save-failed = Unable to save the bookmark.
status-bookmark-name-required = Bookmark name and target are required.
status-bookmark-renamed = Bookmark renamed.
status-bookmark-rename-failed = Unable to rename the bookmark.
status-bookmark-editor-window-failed = Unable to open the bookmark editor window.
status-bookmark-manager-window-failed = Unable to open the bookmark manager window.
status-bookmark-folder-editor-window-failed = Unable to open the bookmark folder editor window.
status-bookmark-folder-created = Bookmark folder created.
status-bookmark-folder-save-failed = Unable to save the bookmark folder.
status-bookmark-folder-renamed = Bookmark folder renamed.
status-bookmark-folder-rename-failed = Unable to rename the bookmark folder.
status-bookmark-folder-name-required = Bookmark folder name is required.
status-bookmark-folder-removed = Bookmark folder removed.
status-bookmark-folder-remove-failed = Unable to remove the bookmark folder.
status-bookmark-folder-delete-window-failed = Unable to open the bookmark folder delete confirmation window.
status-bookmark-removed = Bookmark removed.
status-bookmark-remove-failed = Unable to remove the bookmark.
status-bookmark-removal-save-failed = Unable to save the bookmark removal.
status-bookmark-order-updated = Bookmark order updated.
status-bookmark-order-save-failed = Unable to save the bookmark order.
status-bookmark-moved = Bookmark moved.
status-bookmark-move-save-failed = Unable to save the bookmark move.
status-bookmark-backup-copied = Bookmark backup copied to the clipboard.
status-bookmark-backup-failed = Unable to back up bookmarks: { $error }
status-bookmark-imported = Bookmarks imported from the clipboard.
status-bookmark-import-persist-failed = Unable to persist imported bookmarks.
status-bookmark-import-invalid = Clipboard does not contain a valid bookmark backup.
status-bookmark-folder-missing = Unable to open bookmark: the folder no longer exists.
status-bookmark-path-unavailable = Unable to open bookmark: the folder path is unavailable or invalid.
status-bookmark-opened = Bookmark opened.
status-bookmark-open-failed = Unable to open bookmark: { $error }
status-bookmark-file-launcher-unavailable = File launcher is unavailable
status-run-log-missing = Файл більше не існує.
status-run-log-opened = Відкрито.
status-run-log-open-failed = Не вдалося відкрити: { $error }
status-lua-bookmark-need-folder = Lua bookmarks require a filesystem folder.
status-lua-bookmark-completed = Lua bookmark completed.
status-lua-bookmark-timed-out = Lua bookmark timed out.
status-lua-bookmark-failed = Lua bookmark failed: { $error }
status-bookmark-html-exported = Bookmarks exported as HTML.
status-bookmark-html-imported = Bookmarks imported from HTML.
status-bookmark-backup-saved = Bookmark backup saved.
status-bookmark-backup-restored = Bookmark backup restored.
status-bookmark-browser-imported = Bookmarks imported from another browser.
status-bookmark-separator-added = Separator added.
status-bookmark-undone = Bookmark change undone.
status-bookmark-redone = Bookmark change redone.
status-bookmark-nothing-to-undo = Nothing to undo.
status-bookmark-nothing-to-redo = Nothing to redo.
status-rename-f2-hint = F2: Вибрати все / ім’я файлу без розширення

# Loading bar shown for UI work running longer than 0.5 s.
busy-loading-folder = Завантаження папки…
busy-searching = Пошук…
busy-running-command = Виконання команди…
busy-opening = Відкриття…
busy-clipboard = Оновлення буфера обміну…
busy-lock-owners = Пошук процесів, що блокують…
busy-clearing-cache = Очищення кешу ескізів…
busy-signing-in = Вхід…
busy-remote = Підключення до віддаленого вузла…
busy-bookmarks = Обробка закладок…
busy-loading-preview = Завантаження попереднього перегляду…
status-thumbnail-quota-full = Квоту ескізів заповнено ({ $used } / { $limit })
status-lock-closing-owners = Запит на закриття застосунків: { $count }…
status-lock-owners-closed = Застосунки, що використовували вибрані елементи, закрито.
status-lock-no-closable-owners = Жоден застосунок, що використовує вибрані елементи, не можна безпечно закрити.
status-paste-started = Вставлення…
status-paste-finished = Вставлення завершено
status-paste-failed = Не вдалося вставити
status-paste-partial = Не вдалося вставити деякі файли.
status-paste-cancelled = Вставлення файлів скасовано
status-paste-read-only = Неможливо вставити: у це розташування не можна записувати.
status-paste-no-destination = Неможливо вставити: немає доступної папки призначення.
status-paste-empty = Неможливо вставити: буфер обміну порожній.
status-paste-unsupported = Неможливо вставити: у буфері обміну немає підтримуваних файлів.
status-paste-orphaned = Неможливо вставити: застосунок, з якого скопійовано файли, закрито, тому буфер обміну їх більше не містить. Скопіюйте їх знову.
status-paste-modal = Неможливо вставити: спершу закрийте активний діалог.
status-paste-focus = Неможливо вставити файли сюди: спершу перемістіть фокус на список файлів місця призначення.
status-mount-ejected = { $name } вийнято, його можна безпечно від’єднати.
status-mount-eject-failed = Не вдалося вийняти { $name }: { $reason }
