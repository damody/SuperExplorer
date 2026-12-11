param(
    [string]$Executable = "$PSScriptRoot\..\target\debug\SuperExplorer.exe",
    [string]$OutputDirectory = "$PSScriptRoot\..\build\details-right-click-new-folder",
    [int]$FileCount = 300,
    [int]$FolderCount = 40
)

# Details view with many items:
#  1. Right-click outside the Name column of a row opens the folder background menu
#     (selection cleared, New (W) available), just like right-clicking empty space.
#  2. After several right-click menus (dismissed with Esc, or replaced by another
#     right-click while open), right-click, W, F still creates a new folder, and its inline
#     rename editor is focused and scrolled into view even when the new folder sorts far
#     away from the current scroll position.

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'UitestHeadful.psm1') -Force
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
$fixture = Join-Path $OutputDirectory ('fixture-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $fixture -Force
foreach ($index in 1..$FolderCount) {
    $null = New-Item -ItemType Directory -Path (Join-Path $fixture ('dir-{0:D3}' -f $index))
}
foreach ($index in 1..$FileCount) {
    [IO.File]::WriteAllText((Join-Path $fixture ('file-{0:D4}.txt' -f $index)), "item $index")
}
$createdName = 'created-with-w-f'
$created = Join-Path $fixture $createdName
$steps = [Collections.Generic.List[string]]::new()

function Get-HeaderElement([string]$Name) {
    # Details headers are UIA groups named "Name, sorted ..." (the sort column) or "Sort by <column>".
    Find-UitestElement -Root $context.Root -Description "column header $Name" -Predicate {
        param($element)
        $element.Current.ControlType -eq [Windows.Automation.ControlType]::Group -and
            ($element.Current.Name -like "$Name, sorted*" -or $element.Current.Name -eq "Sort by $Name") -and
            $element.Current.BoundingRectangle.Width -gt 0
    }
}

function Get-ListViewport {
    $root = $context.Root.Current.BoundingRectangle
    $nameHeader = (Get-HeaderElement 'Name').Current.BoundingRectangle
    [pscustomobject]@{ Top = $nameHeader.Bottom; Bottom = $root.Bottom - 40 }
}

function Get-FullyVisibleRows {
    $viewport = Get-ListViewport
    @(Get-UitestFileItems -Root $context.Root | Where-Object {
        $bounds = $_.Current.BoundingRectangle
        $bounds.Top -ge $viewport.Top -and $bounds.Bottom -le $viewport.Bottom
    } | Sort-Object { $_.Current.BoundingRectangle.Top })
}

function Send-RightClickAt([int]$X, [int]$Y) {
    if (-not [RustExplorerUitest.Native]::SetCursorPosDpiAware($X, $Y)) { throw "cursor positioning failed at ($X,$Y)" }
    [RustExplorerUitest.Native]::mouse_event(0x0008, 0, 0, 0, [UIntPtr]::Zero)
    [RustExplorerUitest.Native]::mouse_event(0x0010, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 250
}

function Invoke-RightClickOnRow($Row, [string]$Where) {
    $bounds = $Row.Current.BoundingRectangle
    $y = [int]($bounds.Top + $bounds.Height / 2)
    $x = if ($Where -eq 'name') {
        [int]($bounds.Left + 120)
    } else {
        $date = (Get-HeaderElement 'Date modified').Current.BoundingRectangle
        [int]($date.Left + $date.Width / 2)
    }
    $label = $Row.Current.Name
    Send-RightClickAt -X $x -Y $y
    $label
}

$context = Start-UitestExplorer -InitialPath $fixture -OutputDirectory $OutputDirectory `
    -Executable $Executable -SkipBuild -AdditionalEnvironment @{ EXPLORER_AUTO_CLOSE_MS = '120000' }
try {
    Add-Type -Namespace RustExplorerUitest -Name ClassName -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hWnd, System.Text.StringBuilder name, int count);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
'@ -ErrorAction SilentlyContinue
    function Get-PopupClass {
        $foreground = [RustExplorerUitest.ClassName]::GetForegroundWindow()
        $class = [Text.StringBuilder]::new(256)
        [void][RustExplorerUitest.ClassName]::GetClassName($foreground, $class, 256)
        $class.ToString()
    }
    $null = Find-UitestFileItem -Root $context.Root -Name 'dir-001'

    # Scroll to the end of the listing so the new folder (sorted among the folders at the top)
    # starts far outside the viewport.
    $viewport = Get-ListViewport
    $root = $context.Root.Current.BoundingRectangle
    [void][RustExplorerUitest.Native]::SetCursorPosDpiAware([int]($root.Left + 1200), [int]($viewport.Top + 200))
    foreach ($tick in 1..80) { [RustExplorerUitest.Native]::mouse_event(0x0800, 0, 0, [uint32]4294967176, [UIntPtr]::Zero) }
    Start-Sleep -Milliseconds 800
    $rows = Get-FullyVisibleRows
    if ($rows.Count -lt 6) { throw "expected a full page of rows, got $($rows.Count)" }
    if ($rows[0].Current.Name -like 'dir-*') { throw 'listing did not scroll away from the folders' }

    # Several menus: background menu from the Date column, item menu from the Name column, each
    # dismissed with Esc or replaced by the next right-click while it is still open.
    $plan = @(
        @{ Row = 1; Where = 'date'; Dismiss = 'esc' },
        @{ Row = 2; Where = 'name'; Dismiss = 'esc' },
        @{ Row = 3; Where = 'date'; Dismiss = 'replace' },
        @{ Row = 4; Where = 'name'; Dismiss = 'replace' },
        @{ Row = 5; Where = 'date'; Dismiss = 'esc' },
        @{ Row = 2; Where = 'name'; Dismiss = 'esc' }
    )
    foreach ($round in $plan) {
        $rows = Get-FullyVisibleRows
        $clicked = [Diagnostics.Stopwatch]::StartNew()
        $label = Invoke-RightClickOnRow -Row $rows[$round.Row] -Where $round.Where
        do {
            $popup = Get-PopupClass
            if ($popup -like 'SuperExplorer.ImmersivePopup*' -or $popup -eq '#32768') { break }
            Start-Sleep -Milliseconds 50
        } while ($clicked.ElapsedMilliseconds -lt 6000)
        $menuMs = $clicked.ElapsedMilliseconds
        if ($popup -notlike 'SuperExplorer.ImmersivePopup*' -and $popup -ne '#32768') {
            throw "no context menu after right-click on $($round.Where) of '$label' (foreground=$popup)"
        }
        $selected = Get-UitestSelectedCount -Root $context.Root
        if ($round.Where -eq 'date' -and $selected -ne 0) {
            throw "right-click outside Name on '$label' kept $selected selected item(s); expected the folder background menu"
        }
        if ($round.Where -eq 'name' -and $selected -ne 1) {
            throw "right-click on the name of '$label' selected $selected item(s); expected exactly that item"
        }
        $steps.Add("$($round.Where) right-click on '$label' -> menu after ${menuMs}ms, selected=$selected, dismiss=$($round.Dismiss)")
        if ($round.Dismiss -eq 'esc') {
            Send-UitestKey -Key 0x1B -DelayMilliseconds 400
        }
    }
    Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'before-new-folder.png')

    # Final gesture: right-click outside Name on a row near the bottom, then W, F.
    $rows = Get-FullyVisibleRows
    $label = Invoke-RightClickOnRow -Row $rows[$rows.Count - 2] -Where 'date'
    $clicked = [Diagnostics.Stopwatch]::StartNew()
    while ((Get-PopupClass) -notlike 'SuperExplorer.ImmersivePopup*' -and (Get-PopupClass) -ne '#32768' -and
            $clicked.ElapsedMilliseconds -lt 6000) {
        Start-Sleep -Milliseconds 50
    }
    if ((Get-UitestSelectedCount -Root $context.Root) -ne 0) { throw 'final right-click did not open the background menu' }
    Send-UitestKey -Key 0x57 -DelayMilliseconds 500
    Send-UitestKey -Key 0x46 -DelayMilliseconds 300
    $steps.Add("date right-click on '$label', W, F")
    $viewport = Get-ListViewport
    $editor = Find-UitestElement -Root $context.Root -Description 'focused inline rename editor' -TimeoutSeconds 15 -Predicate {
        param($element)
        $element.Current.ControlType -eq [Windows.Automation.ControlType]::Edit -and
            $element.Current.HasKeyboardFocus -and $element.Current.BoundingRectangle.Top -gt $viewport.Top - 1
    }
    $editorBounds = $editor.Current.BoundingRectangle
    if ($editorBounds.Top -lt $viewport.Top -or $editorBounds.Bottom -gt $viewport.Bottom) {
        throw "rename editor is outside the list viewport: editor=$editorBounds viewport=$($viewport.Top)..$($viewport.Bottom)"
    }
    Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'rename-active.png')

    # Paste the name: SendKeys text would be composed by an active Chinese IME.
    Set-UitestClipboardText -Text $createdName
    Send-UitestKey -Key 0x56 -Modifiers @(0x11) -DelayMilliseconds 300
    Send-UitestKey -Key 0x0D -DelayMilliseconds 300
    Wait-UitestPath -Path $created
    $item = Find-UitestFileItem -Root $context.Root -Name $createdName
    $itemBounds = $item.Current.BoundingRectangle
    if ($itemBounds.Top -lt $viewport.Top -or $itemBounds.Bottom -gt $viewport.Bottom) {
        throw "created folder row is not visible: row=$itemBounds"
    }
    $pattern = $null
    if (-not ($item.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern) -and
            ([Windows.Automation.SelectionItemPattern]$pattern).Current.IsSelected)) {
        throw 'created folder is not the selected item'
    }
    $folders = @(Get-ChildItem -LiteralPath $fixture -Directory)
    if ($folders.Count -ne $FolderCount + 1) { throw "expected one new folder, found $($folders.Count - $FolderCount)" }
    Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'created.png')
    [ordered]@{
        status = 'PASS'; items = $FileCount + $FolderCount; steps = $steps
        created_folder = $created; editor_visible = $true; created_selected = $true; executable = $Executable
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $OutputDirectory 'report.json') -Encoding utf8
    'PASS'
    $steps
} catch {
    Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'failed.png')
    $steps
    throw
} finally {
    Stop-UitestExplorer -Context $context
}
