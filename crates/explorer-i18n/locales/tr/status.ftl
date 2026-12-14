# SuperExplorer status, transfer, preview, and operation messages.

copy-items =
    { $count ->
        [one] { $count } öğeyi kopyala
       *[other] { $count } öğeyi kopyala
    }

move-items =
    { $count ->
        [one] { $count } öğeyi taşı
       *[other] { $count } öğeyi taşı
    }

recycle-items =
    { $count ->
        [one] { $count } öğeyi Geri Dönüşüm Kutusu’na taşı
       *[other] { $count } öğeyi Geri Dönüşüm Kutusu’na taşı
    }

permanent-delete-items =
    { $count ->
        [one] { $count } öğeyi kalıcı olarak sil
       *[other] { $count } öğeyi kalıcı olarak sil
    }

gdrive-trash-items =
    { $count ->
        [one] { $count } öğeyi Google Drive çöp kutusuna taşı
       *[other] { $count } öğeyi Google Drive çöp kutusuna taşı
    }

shortcut-items =
    { $count ->
        [one] { $count } öğe için kısayol oluştur
       *[other] { $count } öğe için kısayol oluştur
    }

extra-items =
    { $count ->
        [one] { $first } ({ $count } öğe daha)
       *[other] { $first } ({ $count } öğe daha)
    }

clipboard-source = Kaynak sistem panosu tarafından sağlandı

op-new-folder = Yeni klasör | { $path }

op-new-file = Yeni dosya | { $path }

op-rename = Yeniden adlandır | { $from } → { $to }

op-chmod = İzinleri değiştir | { $path } → { $mode }

op-copy-route = { $action } | { $source } → { $destination }

op-move-route = { $action } | { $source } → { $destination }

op-recycle-route = { $action } | { $source }

op-permanent-delete-route = { $action } | { $source }

op-gdrive-trash-route = { $action } | { $source }

op-shortcut-route = { $action } | { $source }

op-preparing-copy = Kopyalama hazırlanıyor

op-copying = Kopyalanıyor

op-copy-complete = Kopyalama tamamlandı

op-preparing-move = Taşıma hazırlanıyor

op-moving = Taşınıyor

op-move-complete = Taşıma tamamlandı

op-preparing = Hazırlanıyor

op-processing = İşleniyor

op-complete = Bitti

op-finalizing = Sonlandırılıyor

op-progress-items = { $summary } | { $phase } | İlerleme { $completed }/{ $total }

op-progress-bytes = { $summary } | { $phase } { $percent }% ({ $bytes } / { $total-bytes }){ $speed } | İlerleme { $completed }/{ $total }

op-progress-unknown = { $summary } | { $phase } { $bytes }{ $speed } | İlerleme { $completed }/{ $total }

op-finished = { $phase } | { $summary }

op-done = { $summary } | Bitti

op-cancelled = { $summary } | İptal edildi

op-failed = { $summary } | Başarısız: { $error }

op-partial = { $summary } | Kısmi: { $succeeded }/{ $total } başarılı

op-cancelling = { $summary } | İptal ediliyor

op-success-route = Başarılı | { $route }

op-skipped-route = Atlandı | { $route }

op-cancelled-route = İptal edildi | { $route }

op-partial-status = Kısmi

op-failed-status = Başarısız

op-error-code =  | Hata kodu { $code }

op-speed-prefix =  | { $speed }
op-failure-detail = { $status } | { $route } | { $operation } | { $detail }{ $native }
op-no-destination = Hedef sağlanmadı

op-no-source = Kaynak sağlanmadı

apk-installing = Yükleniyor: { $name } → { $target }

apk-installed = Yüklendi: { $name } → { $target }

apk-cancelled = { $name } öğesinin { $target } konumuna yüklenmesi iptal edildi

apk-timeout = { $name } öğesinin { $target } konumuna yüklenmesi zaman aşımına uğradı

apk-failed = { $name } öğesinin { $target } konumuna yüklenmesi başarısız: { $error }

apk-check-device = Cihaz bağlantısını ve APK’yı kontrol edip yeniden deneyin
status-no-selection = Hiçbir öğe seçilmedi

status-details-unavailable = Ayrıntılar yüklenemedi

status-item-count =
    { $count ->
        [one] { $count } öğe
       *[other] { $count } öğe
    }

status-preview-select-one = Önizlemek için bir öğe seçin

status-preview-failed = Bu dosya için önizleme oluşturulamadı

status-preview-loading = Önizleme yükleniyor…

status-preview-item-failed = Önizleme öğesi yüklenemedi

status-preview-select-single = Önizlemek için tek bir öğe seçin

status-no-transfers = Bu oturumda dosya işlemi yok

status-thumbnail-cleared = Küçük resim önbelleği temizlendi

status-thumbnail-clear-partial = Küçük resim önbelleği tam olarak temizlenemedi; yeniden deneyebilirsiniz, göz atma çalışmaya devam eder

status-invalid-folder-name = Geçersiz klasör adı. Düzeltip yeniden deneyin.

status-name-conflict = Bu ada sahip bir öğe zaten var.

status-context-menu-unresponsive = Bağlam menüsü yanıt vermedi. Çalışmaya devam edebilirsiniz.

status-cannot-go-forward = İleri gidilemiyor

status-partial-folders = Bazı klasörler listelenemedi.

status-cannot-list-folder = Klasör listelenemedi.

status-cannot-cancel-disconnected = İptal edilemiyor: dosya hizmeti bağlı değil.

status-cannot-cancel-operation = Dosya işlemi iptal edilemedi: { $error }

status-cannot-load-folder = Klasör yüklenemedi. Yeniden deneyin.

status-drive-free-of = { $total } içinden { $free } boş

status-no-media = Ortam yok

status-disconnected = Bağlantı kesildi

status-access-denied = Erişim reddedildi

status-capacity-unavailable = Kapasite kullanılamıyor

status-waiting-file-count = File Count bekleniyor…

status-file-count-limit = File Count’a bağlı olduğu için başlatılmadı

status-file-count-over-limit = File Count sınırı aştığı için başlatılmadı

status-file-count-pending-label = Limit

transfer-upload = Hedefe karşıya yükleme

transfer-download = Kaynaktan indirme

transfer-conflict-inspection = Hedef çakışma denetimi
transfer-local-copy = Yerel kopyalama
transfer-source-delete = Taşıdıktan sonra kaynağı sil
transfer-provider-panic = Aktarım sağlayıcısı hatası
transfer-no-diagnostic = Altta yatan hata sağlanmadı
transfer-cancelling = İptal ediliyor

transfer-cancel = İptal

status-details-view = Ayrıntılar görünümü
status-icon-view = Simge görünümü
status-error = Hata · 
status-loading = Yükleniyor · 
status-items-selected = { $count } öğe — { $selected } seçili
status-operation-progress = İşlem { $completed }/{ $total } · { $name }
status-search-cancelled = Arama iptal edildi · 
status-search-error = Arama hatası · 
status-search-fallback = Aranıyor (dosya sistemi yedek yolu; dizin yok) · 
status-search-indexed = Aranıyor (dizin + yedek yol) · 
status-search-partial = Kısmi arama sonuçları · 
status-search-results = Arama sonuçları · 
status-lock-close-cancelled = Uygulamaların kapatılması iptal edildi.
status-lock-discovery-timeout = Kilit sahibi keşfi zaman aşımına ulaştı.
status-lock-finding = Seçili öğeyi kullanan uygulamalar aranıyor…
status-lock-owners-found = { $count } uygulama seçili öğeyi kullanıyor.
status-lock-partial-close = Bazı uygulamalar kapanmadı. Hiçbir işlem zorla sonlandırılmadı.
status-lock-retry-limit = Yeniden deneme sınırına ulaşıldı. Öğe silinmedi.
status-lock-retrying = Silme işlemi yeniden deneniyor…
status-lock-unidentified = Windows bu öğeyi kullanan uygulamayı tanımlayamadı.
transfer-cancel-operation = Dosya işlemini iptal et
transfer-open-location = Aktarım konumunu aç

status-generic-item = öğe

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
status-run-log-missing = Dosya artık yok.
status-run-log-opened = Açıldı.
status-run-log-open-failed = Açılamadı: { $error }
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
status-rename-f2-hint = F2: Tümünü / uzantısız dosya adını seç

# Loading bar shown for UI work running longer than 0.5 s.
busy-loading-folder = Klasör yükleniyor…
busy-searching = Aranıyor…
busy-running-command = Komut çalıştırılıyor…
busy-opening = Açılıyor…
busy-clipboard = Pano güncelleniyor…
busy-lock-owners = Kilitleyen işlemler aranıyor…
busy-clearing-cache = Küçük resim önbelleği temizleniyor…
busy-signing-in = Oturum açılıyor…
busy-remote = Uzak ana bilgisayara bağlanılıyor…
busy-bookmarks = Yer imleri işleniyor…
busy-loading-preview = Önizleme yükleniyor…
status-thumbnail-quota-full = Küçük resim kotası dolu ({ $used } / { $limit })
status-lock-closing-owners = { $count } uygulamadan kapanması isteniyor…
status-lock-owners-closed = Seçili öğeleri kullanan uygulamalar kapatıldı.
status-lock-no-closable-owners = Seçili öğeleri kullanan hiçbir uygulama güvenli bir şekilde kapatılamıyor.
status-paste-started = Yapıştırılıyor…
status-paste-finished = Yapıştırma tamamlandı
status-paste-failed = Yapıştırma başarısız oldu
status-paste-partial = Bazı dosyalar yapıştırılamadı.
status-paste-cancelled = Dosya yapıştırma iptal edildi
status-paste-read-only = Yapıştırılamıyor: Bu konuma yazılamıyor.
status-paste-no-destination = Yapıştırılamıyor: Kullanılabilir hedef klasör yok.
status-paste-empty = Yapıştırılamıyor: Pano boş.
status-paste-unsupported = Yapıştırılamıyor: Panoda desteklenen dosya yok.
status-paste-orphaned = Yapıştırılamıyor: Dosyaların kopyalandığı uygulama kapandığı için pano artık bu dosyaları içermiyor. Yeniden kopyalayın.
status-paste-modal = Yapıştırılamıyor: Önce etkin iletişim kutusunu kapatın.
status-paste-focus = Dosyalar buraya yapıştırılamıyor: Önce hedef dosya listesine odaklanın.
status-mount-ejected = { $name } çıkarıldı ve güvenle kaldırılabilir.
status-mount-eject-failed = { $name } çıkarılamadı: { $reason }
