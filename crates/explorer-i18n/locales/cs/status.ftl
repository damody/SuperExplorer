# SuperExplorer status, transfer, preview, and operation messages.

copy-items =
    { $count ->
        [one] Kopírovat { $count } položku
        [few] Kopírovat { $count } položky
        [many] Kopírovat { $count } položek
       *[other] Kopírovat { $count } položek
    }

move-items =
    { $count ->
        [one] Přesunout { $count } položku
        [few] Přesunout { $count } položky
        [many] Přesunout { $count } položek
       *[other] Přesunout { $count } položek
    }

recycle-items =
    { $count ->
        [one] Přesunout { $count } položku do koše
        [few] Přesunout { $count } položky do koše
        [many] Přesunout { $count } položek do koše
       *[other] Přesunout { $count } položek do koše
    }

permanent-delete-items =
    { $count ->
        [one] Odstranit trvale { $count } položku
        [few] Odstranit trvale { $count } položky
        [many] Odstranit trvale { $count } položek
       *[other] Odstranit trvale { $count } položek
    }

gdrive-trash-items =
    { $count ->
        [one] Přesunout { $count } položku do koše Google Drive
        [few] Přesunout { $count } položky do koše Google Drive
        [many] Přesunout { $count } položek do koše Google Drive
       *[other] Přesunout { $count } položek do koše Google Drive
    }

shortcut-items =
    { $count ->
        [one] Vytvořit zástupce pro { $count } položku
        [few] Vytvořit zástupce pro { $count } položky
        [many] Vytvořit zástupce pro { $count } položek
       *[other] Vytvořit zástupce pro { $count } položek
    }

extra-items =
    { $count ->
        [one] { $first } (ještě { $count } položka)
        [few] { $first } (ještě { $count } položky)
        [many] { $first } (ještě { $count } položek)
       *[other] { $first } (ještě { $count } položek)
    }

clipboard-source = Zdroj poskytnutý systémovou schránkou

op-new-folder = Nová složka | { $path }

op-new-file = Nový soubor | { $path }

op-rename = Přejmenovat | { $from } → { $to }

op-chmod = Změnit oprávnění | { $path } → { $mode }

op-copy-route = { $action } | { $source } → { $destination }

op-move-route = { $action } | { $source } → { $destination }

op-recycle-route = { $action } | { $source }

op-permanent-delete-route = { $action } | { $source }

op-gdrive-trash-route = { $action } | { $source }

op-shortcut-route = { $action } | { $source }

op-preparing-copy = Příprava kopírování

op-copying = Kopírování

op-copy-complete = Kopírování dokončeno

op-preparing-move = Příprava přesunu

op-moving = Přesouvání

op-move-complete = Přesun dokončen

op-preparing = Příprava

op-processing = Zpracování

op-complete = Hotovo

op-finalizing = Dokončování

op-progress-items = { $summary } | { $phase } | Průběh { $completed }/{ $total }

op-progress-bytes = { $summary } | { $phase } { $percent }% ({ $bytes } / { $total-bytes }){ $speed } | Průběh { $completed }/{ $total }

op-progress-unknown = { $summary } | { $phase } { $bytes }{ $speed } | Průběh { $completed }/{ $total }

op-finished = { $phase } | { $summary }

op-done = { $summary } | Hotovo

op-cancelled = { $summary } | Zrušeno

op-failed = { $summary } | Selhalo: { $error }

op-partial = { $summary } | Částečně: { $succeeded }/{ $total } úspěšných

op-cancelling = { $summary } | Rušení

op-success-route = Úspěšné | { $route }

op-skipped-route = Přeskočeno | { $route }

op-cancelled-route = Zrušeno | { $route }

op-partial-status = Částečně

op-failed-status = Selhalo

op-error-code =  | Kód chyby { $code }

op-speed-prefix =  | { $speed }
op-failure-detail = { $status } | { $route } | { $operation } | { $detail }{ $native }
op-no-destination = Cíl není zadán

op-no-source = Zdroj není zadán

apk-installing = Instalace: { $name } → { $target }

apk-installed = Nainstalováno: { $name } → { $target }

apk-cancelled = Instalace { $name } na { $target } zrušena

apk-timeout = Vypršel časový limit instalace { $name } na { $target }

apk-failed = Instalace { $name } na { $target } selhala: { $error }

apk-check-device = Zkontrolujte připojení zařízení a APK a zkuste to znovu
status-no-selection = Nevybrány žádné položky

status-details-unavailable = Podrobnosti se nepodařilo načíst

status-item-count =
    { $count ->
        [one] { $count } položka
        [few] { $count } položky
        [many] { $count } položek
       *[other] { $count } položek
    }

status-preview-select-one = Vyberte položku pro náhled

status-preview-failed = Nelze vytvořit náhled tohoto souboru

status-preview-loading = Načítání náhledu…

status-preview-item-failed = Položku náhledu se nepodařilo načíst

status-preview-select-single = Vyberte jednu položku pro náhled

status-no-transfers = V této relaci nejsou žádné souborové operace

status-thumbnail-cleared = Mezipaměť miniatur vymazána

status-thumbnail-clear-partial = Mezipaměť miniatur se nepodařilo úplně vymazat; můžete to zkusit znovu a procházení stále funguje

status-invalid-folder-name = Neplatný název složky. Opravte ho a zkuste to znovu.

status-name-conflict = Položka s tímto názvem již existuje.

status-context-menu-unresponsive = Místní nabídka neodpověděla. Můžete pokračovat v práci.

status-cannot-go-forward = Nelze jít vpřed

status-partial-folders = Některé složky se nepodařilo vypsat.

status-cannot-list-folder = Složku se nepodařilo vypsat.

status-cannot-cancel-disconnected = Nelze stornovat: souborová služba není připojena.

status-cannot-cancel-operation = Souborovou operaci se nepodařilo stornovat: { $error }

status-cannot-load-folder = Složku se nepodařilo načíst. Zkuste to znovu.

status-drive-free-of = { $free } volných z { $total }

status-no-media = Žádné médium

status-disconnected = Odpojeno

status-access-denied = Přístup odepřen

status-capacity-unavailable = Kapacita není k dispozici

status-waiting-file-count = Čekání na File Count…

status-file-count-limit = Závisí na File Count, proto se nespustilo

status-file-count-over-limit = File Count překročil limit, proto se nespustilo

status-file-count-pending-label = Limit

transfer-upload = Nahrání do cíle

transfer-download = Stažení ze zdroje

transfer-conflict-inspection = Kontrola konfliktů cíle
transfer-local-copy = Místní kopírování
transfer-source-delete = Po přesunutí odstranit zdroj
transfer-provider-panic = Chyba poskytovatele přenosu
transfer-no-diagnostic = Nebyla poskytnuta podkladová chyba
transfer-cancelling = Rušení

transfer-cancel = Storno

status-details-view = Zobrazení Podrobnosti
status-icon-view = Zobrazení Ikony
status-error = Chyba · 
status-loading = Načítání · 
status-items-selected = { $count } položek — vybráno { $selected }
status-operation-progress = Operace { $completed }/{ $total } · { $name }
status-search-cancelled = Hledání zrušeno · 
status-search-error = Chyba hledání · 
status-search-fallback = Hledání (záloha souborového systému; index není k dispozici) · 
status-search-indexed = Hledání (index + záloha) · 
status-search-partial = Částečné výsledky hledání · 
status-search-results = Výsledky hledání · 
status-lock-close-cancelled = Zavírání aplikací bylo zrušeno.
status-lock-discovery-timeout = Zjišťování vlastníka zámku dosáhlo limitu.
status-lock-finding = Hledání aplikací používajících vybranou položku…
status-lock-owners-found =
    { $count ->
        [one] { $count } aplikace používá vybranou položku.
        [few] { $count } aplikace používají vybranou položku.
        [many] { $count } aplikací používá vybranou položku.
       *[other] { $count } aplikací používá vybranou položku.
    }
status-lock-partial-close = Některé aplikace se nezavřely. Žádný proces nebyl násilně ukončen.
status-lock-retry-limit = Byl dosažen limit opakování. Položka nebyla odstraněna.
status-lock-retrying = Opakování odstranění…
status-lock-unidentified = Windows nemohl identifikovat aplikaci používající tuto položku.
transfer-cancel-operation = Zrušit souborovou operaci
transfer-open-location = Otevřít umístění přenosu

status-generic-item = položka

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
status-run-log-missing = Soubor již neexistuje.
status-run-log-opened = Otevřeno.
status-run-log-open-failed = Nelze otevřít: { $error }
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
status-rename-f2-hint = F2: Přepnout výběr všeho / názvu souboru bez přípony

# Loading bar shown for UI work running longer than 0.5 s.
busy-loading-folder = Načítání složky…
busy-searching = Hledání…
busy-running-command = Spouštění příkazu…
busy-opening = Otevírání…
busy-clipboard = Aktualizace schránky…
busy-lock-owners = Hledání blokujících procesů…
busy-clearing-cache = Mazání mezipaměti miniatur…
busy-signing-in = Přihlašování…
busy-remote = Připojování ke vzdálenému hostiteli…
busy-bookmarks = Zpracování záložek…
busy-loading-preview = Načítání náhledu…
status-thumbnail-quota-full = Kvóta miniatur je plná ({ $used } / { $limit })
status-lock-closing-owners = Žádost o zavření aplikací: { $count }…
status-lock-owners-closed = Aplikace používající vybrané položky byly zavřeny.
status-lock-no-closable-owners = Žádnou aplikaci používající vybrané položky nelze bezpečně zavřít.
status-paste-started = Vkládání…
status-paste-finished = Vložení dokončeno
status-paste-failed = Vložení se nezdařilo
status-paste-partial = Některé soubory se nepodařilo vložit.
status-paste-cancelled = Vkládání souborů zrušeno
status-paste-read-only = Nelze vložit: do tohoto umístění nelze zapisovat.
status-paste-no-destination = Nelze vložit: není k dispozici žádná cílová složka.
status-paste-empty = Nelze vložit: schránka je prázdná.
status-paste-unsupported = Nelze vložit: schránka neobsahuje podporované soubory.
status-paste-orphaned = Nelze vložit: aplikace, ze které byly soubory zkopírovány, byla zavřena, takže je schránka již neobsahuje. Zkopírujte je znovu.
status-paste-modal = Nelze vložit: nejprve zavřete aktivní dialog.
status-paste-focus = Soubory sem nelze vložit: nejprve přepněte fokus na seznam souborů cílové složky.
status-mount-ejected = { $name } byl vysunut a lze ho bezpečně odebrat.
status-mount-eject-failed = { $name } nelze vysunout: { $reason }
