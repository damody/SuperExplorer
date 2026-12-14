# SuperExplorer status, transfer, preview, and operation messages.

copy-items =
    { $count ->
        [one] Kopiuj { $count } element
        [few] Kopiuj { $count } elementy
        [many] Kopiuj { $count } elementów
       *[other] Kopiuj { $count } elementy
    }

move-items =
    { $count ->
        [one] Przenieś { $count } element
        [few] Przenieś { $count } elementy
        [many] Przenieś { $count } elementów
       *[other] Przenieś { $count } elementy
    }

recycle-items =
    { $count ->
        [one] Przenieś { $count } element do Kosza
        [few] Przenieś { $count } elementy do Kosza
        [many] Przenieś { $count } elementów do Kosza
       *[other] Przenieś { $count } elementy do Kosza
    }

permanent-delete-items =
    { $count ->
        [one] Usuń trwale { $count } element
        [few] Usuń trwale { $count } elementy
        [many] Usuń trwale { $count } elementów
       *[other] Usuń trwale { $count } elementy
    }

gdrive-trash-items =
    { $count ->
        [one] Przenieś { $count } element do kosza Google Drive
        [few] Przenieś { $count } elementy do kosza Google Drive
        [many] Przenieś { $count } elementów do kosza Google Drive
       *[other] Przenieś { $count } elementy do kosza Google Drive
    }

shortcut-items =
    { $count ->
        [one] Utwórz skrót dla { $count } elementu
        [few] Utwórz skrót dla { $count } elementów
        [many] Utwórz skrót dla { $count } elementów
       *[other] Utwórz skrót dla { $count } elementu
    }

extra-items =
    { $count ->
        [one] { $first } ({ $count } element więcej)
        [few] { $first } ({ $count } elementy więcej)
        [many] { $first } ({ $count } elementów więcej)
       *[other] { $first } ({ $count } elementy więcej)
    }

clipboard-source = Źródło pochodzi z systemowego schowka

op-new-folder = Nowy folder | { $path }

op-new-file = Nowy plik | { $path }

op-rename = Zmień nazwę | { $from } → { $to }

op-chmod = Zmień uprawnienia | { $path } → { $mode }

op-copy-route = { $action } | { $source } → { $destination }

op-move-route = { $action } | { $source } → { $destination }

op-recycle-route = { $action } | { $source }

op-permanent-delete-route = { $action } | { $source }

op-gdrive-trash-route = { $action } | { $source }

op-shortcut-route = { $action } | { $source }

op-preparing-copy = Przygotowywanie kopiowania

op-copying = Kopiowanie

op-copy-complete = Kopiowanie ukończone

op-preparing-move = Przygotowywanie przenoszenia

op-moving = Przenoszenie

op-move-complete = Przenoszenie ukończone

op-preparing = Przygotowywanie

op-processing = Przetwarzanie

op-complete = Gotowe

op-finalizing = Kończenie

op-progress-items = { $summary } | { $phase } | Postęp { $completed }/{ $total }

op-progress-bytes = { $summary } | { $phase } { $percent }% ({ $bytes } / { $total-bytes }){ $speed } | Postęp { $completed }/{ $total }

op-progress-unknown = { $summary } | { $phase } { $bytes }{ $speed } | Postęp { $completed }/{ $total }

op-finished = { $phase } | { $summary }

op-done = { $summary } | Gotowe

op-cancelled = { $summary } | Anulowano

op-failed = { $summary } | Niepowodzenie: { $error }

op-partial = { $summary } | Częściowo: { $succeeded }/{ $total } powiodło się

op-cancelling = { $summary } | Anulowanie

op-success-route = Powodzenie | { $route }

op-skipped-route = Pominięto | { $route }

op-cancelled-route = Anulowano | { $route }

op-partial-status = Częściowo

op-failed-status = Niepowodzenie

op-error-code =  | Kod błędu { $code }

op-speed-prefix =  | { $speed }
op-failure-detail = { $status } | { $route } | { $operation } | { $detail }{ $native }
op-no-destination = Nie podano miejsca docelowego

op-no-source = Nie podano źródła

apk-installing = Instalowanie: { $name } → { $target }

apk-installed = Zainstalowano: { $name } → { $target }

apk-cancelled = Anulowano instalację { $name } na { $target }

apk-timeout = Przekroczono limit czasu instalacji { $name } na { $target }

apk-failed = Niepowodzenie instalacji { $name } na { $target }: { $error }

apk-check-device = Sprawdź połączenie urządzenia i plik APK, a następnie spróbuj ponownie
status-no-selection = Nie zaznaczono żadnych elementów

status-details-unavailable = Nie można wczytać szczegółów

status-item-count =
    { $count ->
        [one] { $count } element
        [few] { $count } elementy
        [many] { $count } elementów
       *[other] { $count } elementy
    }

status-preview-select-one = Wybierz element do podglądu

status-preview-failed = Nie można wygenerować podglądu tego pliku

status-preview-loading = Wczytywanie podglądu…

status-preview-item-failed = Nie można wczytać elementu podglądu

status-preview-select-single = Wybierz jeden element do podglądu

status-no-transfers = Brak operacji na plikach w tej sesji

status-thumbnail-cleared = Wyczyszczono pamięć podręczną miniaturek

status-thumbnail-clear-partial = Nie udało się w pełni wyczyścić pamięci podręcznej miniaturek; można ponowić, przeglądanie nadal działa

status-invalid-folder-name = Nieprawidłowa nazwa folderu. Popraw i spróbuj ponownie.

status-name-conflict = Element o tej nazwie już istnieje.

status-context-menu-unresponsive = Menu kontekstowe nie odpowiedziało. Możesz kontynuować pracę.

status-cannot-go-forward = Nie można przejść dalej

status-partial-folders = Nie można wyświetlić niektórych folderów.

status-cannot-list-folder = Nie można wyświetlić folderu.

status-cannot-cancel-disconnected = Nie można anulować: usługa plików nie jest połączona.

status-cannot-cancel-operation = Nie można anulować operacji na pliku: { $error }

status-cannot-load-folder = Nie można wczytać folderu. Spróbuj ponownie.

status-drive-free-of = { $free } wolne z { $total }

status-no-media = Brak nośnika

status-disconnected = Rozłączono

status-access-denied = Odmowa dostępu

status-capacity-unavailable = Pojemność niedostępna

status-waiting-file-count = Oczekiwanie na File Count…

status-file-count-limit = Zależy od File Count, więc nie uruchomiono

status-file-count-over-limit = File Count przekroczył limit, więc nie uruchomiono

status-file-count-pending-label = Limit

transfer-upload = Wysyłanie do miejsca docelowego

transfer-download = Pobieranie ze źródła

transfer-conflict-inspection = Sprawdzanie konfliktów w miejscu docelowym
transfer-local-copy = Kopiowanie lokalne
transfer-source-delete = Usuń źródło po przeniesieniu
transfer-provider-panic = Błąd dostawcy transferu
transfer-no-diagnostic = Nie podano błędu źródłowego
transfer-cancelling = Anulowanie

transfer-cancel = Anuluj

status-details-view = Widok szczegółów
status-icon-view = Widok ikon
status-error = Błąd · 
status-loading = Ładowanie · 
status-items-selected = { $count } elementów — zaznaczono { $selected }
status-operation-progress = Operacja { $completed }/{ $total } · { $name }
status-search-cancelled = Wyszukiwanie anulowane · 
status-search-error = Błąd wyszukiwania · 
status-search-fallback = Wyszukiwanie (system plików; indeks niedostępny) · 
status-search-indexed = Wyszukiwanie (indeks + zapasowe) · 
status-search-partial = Częściowe wyniki wyszukiwania · 
status-search-results = Wyniki wyszukiwania · 
status-lock-close-cancelled = Zamykanie aplikacji zostało anulowane.
status-lock-discovery-timeout = Wykrywanie właściciela blokady przekroczyło limit czasu.
status-lock-finding = Wyszukiwanie aplikacji używających wybranego elementu…
status-lock-owners-found =
    { $count ->
        [one] { $count } aplikacja używa wybranego elementu.
        [few] { $count } aplikacje używają wybranego elementu.
        [many] { $count } aplikacji używa wybranego elementu.
       *[other] { $count } aplikacje używają wybranego elementu.
    }
status-lock-partial-close = Niektóre aplikacje nie zostały zamknięte. Żaden proces nie został wymuszony.
status-lock-retry-limit = Osiągnięto limit ponowień. Element nie został usunięty.
status-lock-retrying = Ponawianie operacji usuwania…
status-lock-unidentified = System Windows nie mógł zidentyfikować aplikacji używającej tego elementu.
transfer-cancel-operation = Anuluj operację na plikach
transfer-open-location = Otwórz lokalizację transferu

status-generic-item = element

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
status-run-log-missing = Plik już nie istnieje.
status-run-log-opened = Otwarto.
status-run-log-open-failed = Nie można otworzyć: { $error }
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
status-rename-f2-hint = F2: Zaznacz wszystko / nazwę pliku bez rozszerzenia

# Loading bar shown for UI work running longer than 0.5 s.
busy-loading-folder = Wczytywanie folderu…
busy-searching = Wyszukiwanie…
busy-running-command = Wykonywanie polecenia…
busy-opening = Otwieranie…
busy-clipboard = Aktualizowanie schowka…
busy-lock-owners = Wyszukiwanie procesów blokujących…
busy-clearing-cache = Czyszczenie pamięci podręcznej miniatur…
busy-signing-in = Logowanie…
busy-remote = Łączenie z hostem zdalnym…
busy-bookmarks = Przetwarzanie zakładek…
busy-loading-preview = Wczytywanie podglądu…
status-thumbnail-quota-full = Limit miniaturek wyczerpany ({ $used } / { $limit })
status-lock-closing-owners = Prośba o zamknięcie aplikacji: { $count }…
status-lock-owners-closed = Aplikacje używające wybranych elementów zostały zamknięte.
status-lock-no-closable-owners = Żadnej aplikacji używającej wybranych elementów nie można bezpiecznie zamknąć.
status-paste-started = Wklejanie…
status-paste-finished = Wklejanie zakończone
status-paste-failed = Wklejanie nie powiodło się
status-paste-partial = Nie udało się wkleić niektórych plików.
status-paste-cancelled = Wklejanie plików anulowane
status-paste-read-only = Nie można wkleić: ta lokalizacja nie jest zapisywalna.
status-paste-no-destination = Nie można wkleić: brak dostępnego folderu docelowego.
status-paste-empty = Nie można wkleić: schowek jest pusty.
status-paste-unsupported = Nie można wkleić: schowek nie zawiera obsługiwanych plików.
status-paste-orphaned = Nie można wkleić: aplikacja, z której skopiowano pliki, została zamknięta, więc schowek już ich nie zawiera. Skopiuj je ponownie.
status-paste-modal = Nie można wkleić: najpierw zamknij aktywne okno dialogowe.
status-paste-focus = Nie można tu wkleić plików: najpierw ustaw fokus na liście plików miejsca docelowego.
status-mount-ejected = Wysunięto { $name }; można go bezpiecznie odłączyć.
status-mount-eject-failed = Nie można wysunąć { $name }: { $reason }
