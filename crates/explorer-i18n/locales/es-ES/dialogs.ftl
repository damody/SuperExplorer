# SuperExplorer dialogs: Folder Options, About, bookmarks, properties, lock owner, plugins.

dialogs-folder-options = Opciones de carpeta

dialog-about = Acerca de SuperExplorer

dialog-version = Versión

dialog-build-date = Fecha de compilación

dialog-author = Autor

dialog-purpose = Propósito: { $value }

dialog-author-line = Autor: { $name } — { $bio } · { $date }

dialog-community = Comunidad: { $url }

dialog-plugin-safe-mode-title = Modo seguro de complementos

dialog-plugin-safe-mode-body = El modo seguro de complementos está activado. Seleccione los complementos que desea volver a habilitar, elija Aplicar o Aceptar y reinicie SuperExplorer.

dialog-safe-mode-confirm-title = El modo seguro requiere confirmación

dialog-safe-mode-confirm-aria = Se requiere confirmación del modo seguro; Paquete sospechoso: { $package }

dialog-suspect-package = Paquete sospechoso: { $package }

dialog-interface = Interfaz: { $value }

dialog-operation = Operación: { $value }

dialog-confirm-reenable = Confirmar y volver a habilitar

dialog-bookmark-action = Acción de marcador

dialog-delete-bookmark = Eliminar marcador

dialog-delete-bookmark-prompt = ¿Eliminar el marcador “{ $name }”?

dialog-delete-bookmark-note = Esto quita el marcador. Los archivos del disco no se eliminan.

dialog-delete-bookmark-folder = Eliminar carpeta de marcadores

dialog-delete-bookmark-folder-prompt = ¿Eliminar la carpeta de marcadores “{ $name }”?

dialog-delete-bookmark-folder-note =
    { $count ->
        [one] Se quita la carpeta y { $count } elemento de su interior. Los archivos del disco no se eliminan.
       *[other] Se quita la carpeta y { $count } elementos de su interior. Los archivos del disco no se eliminan.
    }

dialog-rename-bookmark-folder = Cambiar nombre de carpeta de marcadores

dialog-bookmark-library = Biblioteca

dialog-new-shortcut = Nuevo acceso directo

dialog-new-remote-shortcut = Nuevo acceso directo remoto

dialog-shortcut-name = Nombre del acceso directo

dialog-shortcut-target = Ruta de destino

dialog-create-remote-shortcut = Crear acceso directo remoto

dialog-cancel-new-shortcut = Cancelar nuevo acceso directo

dialog-properties = { $name } - Propiedades

dialog-properties-aria = Propiedades de { $name }

dialog-general = General

dialog-file-type = Tipo: { $value }

dialog-location = Ubicación: { $value }

dialog-size = Tamaño: { $value }

dialog-date-created = Fecha de creación: { $value }

dialog-date-modified = Fecha de modificación: { $value }

dialog-permissions = Permisos: { $mode }

dialog-file-in-use = Archivo en uso

dialog-items-in-use = Algunos elementos están en uso

dialog-lock-owner-body =
    { $count ->
        [one] Windows no puede eliminar el { $count } elemento seleccionado porque otra aplicación lo está usando.
       *[other] Windows no puede eliminar los { $count } elementos seleccionados porque otra aplicación los está usando.
    }

dialog-apps-using-file = Aplicaciones que usan el archivo

dialog-close-results = Resultados al cerrar aplicaciones

dialog-new-bookmark = Nuevo marcador

dialog-edit-bookmark = Editar marcador

dialog-name-accelerator = Nombre (N)

dialog-location-accelerator = Ubicación (L)

dialog-url-accelerator = URL (L)
dialog-path-accelerator = Path (U)
dialog-tags-accelerator = Tags (T)
dialog-tags-placeholder = Comma-separated tags
dialog-tags-hint = Use tags to search and organize bookmarks

dialog-show-editor-on-save = Mostrar editor al guardar (S)

dialog-lua-source = Código fuente Lua (solo current_folder de solo lectura)

dialog-folder-path-editable = Ruta de carpeta (editable)

dialog-file-path-editable = Ruta de archivo (editable)

dialog-root = Raíz

dialog-folder-options-scrollbar = Barra de desplazamiento vertical de Opciones de carpeta

dialog-new-bookmark-default = Nuevo marcador

dialog-new-folder-default = Nueva carpeta

dialog-new-shortcut-default = Nuevo acceso directo

dialog-shortcut-name-invalid = El nombre del acceso directo debe ser un nombre válido en la carpeta actual.

dialog-shortcut-target-invalid = Escriba una ruta de destino válida.

dialog-shortcut-window-closed = La ventana principal se cerró, por lo que no se pudo crear el acceso directo.

dialog-folder-changed = La carpeta actual cambió. Vuelva a abrir la ventana Nuevo acceso directo.

dialog-remote-unavailable = El servicio remoto no está disponible en este momento.

dialog-shortcut-in-progress = Ya se está creando otro acceso directo.

dialog-allowed = Permitido

dialog-not-allowed = No permitido

dialog-read = Lectura

dialog-write = Escritura

dialog-execute = Ejecución

dialog-owner = Propietario

dialog-group = Grupo

dialog-others = Otros

dialog-remote-folder = Carpeta remota

dialog-remote-file = Archivo remoto

dialog-unavailable = No disponible

dialog-bytes = { $value } bytes

dialog-extension-author-bio = Autor de SuperExplorer y de las extensiones de ejemplo oficiales

dialog-extension-purpose-folder-size = Muestra tamaños de archivo y totaliza recursivamente el tamaño de carpeta en segundo plano.

dialog-extension-purpose-size-map = Muestra cuánto espacio ocupa cada elemento de la carpeta actual como un mapa de áreas.

dialog-extension-purpose-tokei = Cuenta líneas de código en archivos o carpetas con Rust y tokei.

dialog-extension-purpose-lua-tokei = Extensión Lua de ejemplo que cuenta líneas de código.

dialog-extension-purpose-lock-owner = Muestra el programa o servicio que actualmente bloquea un archivo.

dialog-extension-purpose-exif = Sugiere cambios de nombre por lotes a partir de datos EXIF de captura de fotos.

dialog-extension-purpose-7z = Presenta archivos 7-Zip como carpetas virtuales examinables.

dialog-extension-purpose-bulk-folder = Crea muchas carpetas a la vez a partir de una plantilla especificada por el usuario.

dialog-extension-folder-size = Columna de tamaño de carpeta

dialog-extension-size-map = Size Map

dialog-extension-main-code-lines = Líneas de código principales

dialog-extension-code-lines = Líneas de código

dialog-extension-lock-owner = Propietario del bloqueo

dialog-extension-exif = Cambiar nombre desde EXIF

dialog-extension-7z = Carpeta virtual 7-Zip

dialog-extension-bulk-folder = Generador de carpetas por lotes

dialog-git-hash = Hash de Git
dialog-release-date-line = Fecha de publicación: { $value }
dialog-reset = Restablecer
dialog-reset-prompt = ¿Restablecer { $label }? Solo se quita el estado persistido; los archivos actuales no cambian.
dialog-reset-session-label = ventanas y pestañas guardadas
dialog-reset-view-label = configuración de vista guardada
dialog-reset-quick-access-label = elementos anclados de Acceso rápido
dialog-reset-all-label = todo el estado guardado de Explorer
dialog-permanent-delete-prompt =
    { $count ->
        [one] ¿Eliminar permanentemente { $count } elemento? Esta acción no se puede deshacer.
       *[other] ¿Eliminar permanentemente { $count } elementos? Esta acción no se puede deshacer.
    }
dialog-gdrive-trash-prompt =
    { $count ->
        [one] ¿Mover { $count } elemento a la papelera de Google Drive? Se pueden recuperar en drive.google.com durante 30 días. No es la Papelera de Windows.
       *[other] ¿Mover { $count } elementos a la papelera de Google Drive? Se pueden recuperar en drive.google.com durante 30 días. No es la Papelera de Windows.
    }
dialog-permanent-delete-aria =
    { $count ->
        [one] Eliminar permanentemente { $count } elemento
       *[other] Eliminar permanentemente { $count } elementos
    }
dialog-gdrive-trash-aria =
    { $count ->
        [one] Mover { $count } elemento a la papelera de Google Drive
       *[other] Mover { $count } elementos a la papelera de Google Drive
    }

ftp-sign-in = Iniciar sesión en { $host }
ftp-sign-in-unencrypted = Iniciar sesión en { $host } — Esta conexión no está cifrada
dialog-transfer-conflict-title = El destino ya existe
dialog-transfer-conflict-body = ¿Sobrescribir los archivos con el mismo nombre en este destino? Cancelar detiene esta transferencia. En el caso de las carpetas, se conservan los demás archivos del destino.
dialog-transfer-overwrite = Sobrescribir
dialog-new-bookmark-toolbar-folder = Nueva carpeta de la barra de marcadores
dialog-safe-mode-unfinished-body = El intento anterior de cargar o usar esta extensión dejó un registro sin terminar. Es posible que la aplicación se haya cerrado inesperadamente o que el registro no se haya borrado. Esto no demuestra que la extensión sea defectuosa.
dialog-safe-mode-unverified-body = No se pudieron verificar los registros de carga de extensiones, por lo que se ha pausado la carga de extensiones.
dialog-safe-mode-reenable-help = Mantenla desactivada para seguir usando las demás funciones. Permitirla de nuevo borra este registro de protección y deja que la aplicación intente cargarla en el próximo inicio.
dialog-safe-mode-show-details = Mostrar detalles técnicos
dialog-safe-mode-hide-details = Ocultar detalles técnicos
dialog-safe-mode-package-id = ID del paquete:
dialog-safe-mode-keep-disabled = Continuar
dialog-safe-mode-extension-lock-owners = Columna de procesos que bloquean archivos
dialog-safe-mode-extension-code-lines = Columna del número de líneas de código
dialog-safe-mode-extension-folder-size = Columna del tamaño de carpeta
dialog-safe-mode-extension-size-map = Mapa de uso del almacenamiento
dialog-safe-mode-extension-unknown = Extensión no identificada
dialog-owner-name = Propietario: { $value }
dialog-group-name = Grupo: { $value }
dialog-link-target = Destino del vínculo: { $value }
dialog-link-target-missing = (no existe)
dialog-permissions-owner-only = Solo el propietario puede cambiar estos permisos.
dialog-empty-recycle-bin-prompt = Permanently delete all items in the Recycle Bin ({ $count })? This action cannot be undone.
dialog-empty-recycle-bin-aria = Empty Recycle Bin
