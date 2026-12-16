# Local interactive integration; never called by the remote MCP server.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$Packages = @{
    TailRemote = @{
        Version = '2.1.0'
        Name = 'TailRemote-2.1.0-windows-x64-setup.exe'
        Url = 'https://github.com/LewisOrton/tailremote/releases/download/v2.1.0/TailRemote-2.1.0-windows-x64-setup.exe'
        Hash = '278030ed8a3ef81bcd35a5254e8476b7515c9b972a71b517d8edce897c2184dd'
        Signed = $true
    }
    Freefall = @{
        Version = '0.2.0'
        Name = 'Freefall-windows-x64.msi'
        Url = 'https://github.com/walidboulanouar/freefall/releases/download/v0.2.0/Freefall-windows-x64.msi'
        Hash = '2ffaef857ce97a0719af6f79349a1a11cac9f1d2ec482842788fdda46cc37ab4'
        Signed = $false
    }
}
# Start-Process joins ArgumentList into a Win32 command line. Quote each
# argument according to CommandLineToArgvW rules; never invoke a shell.
function Quote-Native([string]$Value) {
    $escaped = [regex]::Replace($Value, '(\\*)"', '$1$1\"')
    $escaped = [regex]::Replace($escaped, '(\\+)$', '$1$1')
    return '"' + $escaped + '"'
}
function Invoke-Native([string]$Exe, [string[]]$Arguments) {
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
        throw 'Componente ausente. Instale o pacote oficial primeiro.'
    }
    $line = ($Arguments | ForEach-Object { Quote-Native $_ }) -join ' '
    $p = Start-Process -FilePath $Exe -ArgumentList $line -NoNewWindow -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "Componente encerrou com codigo $($p.ExitCode)." }
}
function Test-AppName([string]$Name) {
    if ($Name -notmatch '^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$') { return $false }
    $stem = $Name.ToLowerInvariant() -replace '\.exe$', ''
    return $stem -notin @('cmd','powershell','pwsh','windowsterminal','wt','regedit','taskmgr','keepass','keepassxc','1password','bitwarden','credentialui','logonui','lsass','devspacepcbridge','tailremote','freefall-windows')
}
function New-PrivateClientArgs([string]$App, [string]$Task, [string]$Mode, [int]$Port) {
    if (-not (Test-AppName $App)) { throw 'Informe um executavel de aplicativo permitido.' }
    if ([string]::IsNullOrWhiteSpace($Task) -or $Task.Length -gt 4000 -or $Task.Contains([char]0)) {
        throw 'Instrucao invalida (maximo 4000 caracteres).'
    }
    if ($Mode -notin @('dry-run','guide','background')) { throw 'Modo indisponivel.' }
    if ($Port -lt 1024 -or $Port -gt 65535) { throw 'Porta invalida.' }
    return @('--brain', "ws://127.0.0.1:$Port/v1/session", '--private', $App,
        '--mode', $Mode, '--seconds', '120', '--text', $Task)
}
function Get-CompanionPackage([string]$Name) {
    $package = $Packages[$Name]
    if (-not $package) { throw 'Pacote desconhecido.' }
    $dir = Join-Path $env:LOCALAPPDATA 'DevSpacePCBridge\Companions'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $target = Join-Path $dir $package.Name
    $temp = Join-Path $dir ([guid]::NewGuid().ToString() + '.download')
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $package.Url -OutFile $temp -TimeoutSec 180
        if ((Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash -ne $package.Hash) {
            throw 'SHA-256 incorreto; download rejeitado.'
        }
        # Verify signature using the original file extension (the .download
        # extension is not recognized as an Authenticode format).
        $verified = Join-Path $dir ([guid]::NewGuid().ToString() + [IO.Path]::GetExtension($package.Name))
        Move-Item -LiteralPath $temp -Destination $verified
        $temp = $verified
        if ($package.Signed) {
            $signature = Get-AuthenticodeSignature -LiteralPath $temp
            if ($signature.Status -ne 'Valid') { throw 'Assinatura Authenticode invalida.' }
        }
        Move-Item -LiteralPath $temp -Destination $target -Force
        Write-Host "Pacote verificado: $target"
        if (-not $package.Signed) { Write-Host 'ATENCAO: Freefall Windows preview nao possui assinatura digital.' }
        Write-Host 'Nenhum instalador foi executado. Revise e instale localmente se desejar.'
    } finally {
        Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
    }
}
function Read-VoiceText {
    # Windows System.Speech uses an installed desktop recognizer. No audio
    # is sent by the Bridge to any model or remote host.
    Add-Type -AssemblyName System.Speech
    $engines = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers()
    if ($engines.Count -eq 0) { throw 'Nenhum reconhecedor de voz local instalado. Use texto.' }
    $selected = $engines | Where-Object { $_.Culture.Name -eq 'pt-BR' } | Select-Object -First 1
    if (-not $selected) {
        $selected = $engines | Where-Object { $_.Culture.Name -eq (Get-Culture).Name } | Select-Object -First 1
    }
    if (-not $selected) { throw 'Reconhecedor local para seu idioma indisponivel. Use texto.' }
    $engine = New-Object System.Speech.Recognition.SpeechRecognitionEngine($selected)
    try {
        $engine.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
        $engine.SetInputToDefaultAudioDevice()
        $engine.InitialSilenceTimeout = [TimeSpan]::FromSeconds(8)
        $engine.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(900)
        Write-Host "Microfone local ativo ($($selected.Culture.Name)); fale agora."
        $result = $engine.Recognize([TimeSpan]::FromSeconds(12))
        if (-not $result -or [string]::IsNullOrWhiteSpace($result.Text)) { throw 'Nenhuma fala reconhecida.' }
        return $result.Text
    } finally {
        $engine.Dispose()
    }
}
function Get-FreePort {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback,0)
    try {
        $listener.Start()
        return ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    } finally { $listener.Stop() }
}
function Start-FreefallTask([bool]$Voice) {
    $root = Join-Path $env:ProgramFiles 'Freefall'
    $client = Join-Path $root 'bin\freefall-windows.exe'
    $python = Join-Path $root 'brain\python\python.exe'
    if (-not (Test-Path -LiteralPath $client -PathType Leaf) -or
        -not (Test-Path -LiteralPath $python -PathType Leaf)) {
        throw 'Instale o MSI Freefall Windows preview primeiro.'
    }
    $app = Read-Host 'Aplicativo em execucao (ex.: notepad.exe)'
    if (-not (Test-AppName $app)) { throw 'Aplicativo invalido ou bloqueado.' }
    $mode = Read-Host 'Modo [Enter=dry-run, guide, background]'
    if ([string]::IsNullOrWhiteSpace($mode)) { $mode = 'dry-run' }
    if ($mode -notin @('dry-run','guide','background')) { throw 'Modo invalido.' }
    if ($Voice) {
        $task = Read-VoiceText
        Write-Host "Transcricao local: $task"
        if ((Read-Host 'Digite ENVIAR para usar a transcricao') -cne 'ENVIAR') { return }
    } else { $task = Read-Host 'O que voce quer fazer?' }
    $port = Get-FreePort
    $args = New-PrivateClientArgs $app $task $mode $port
    Write-Host 'Freefall recebe texto, imagens e acessibilidade do aplicativo selecionado.'
    Write-Host 'O modelo configurado no Freefall pode receber esses dados e gerar custos.'
    Write-Host 'A sessao termina em ate 120 segundos; Esc duas vezes interrompe.'
    if ($mode -eq 'background') {
        Write-Host 'Background pode modificar o aplicativo. O controle MCP e independente.'
    }
    if ((Read-Host "Digite INICIAR para autorizar $mode somente em $app") -cne 'INICIAR') { return }
    $brainArgs = @('-B','-m','freefall.cli','serve','--host','127.0.0.1','--port',"$port")
    $line = ($brainArgs | ForEach-Object { Quote-Native $_ }) -join ' '
    $brain = Start-Process -FilePath $python -ArgumentList $line -NoNewWindow -PassThru
    try {
        $ready = $false
        for ($i = 0; $i -lt 100; $i++) {
            $brain.Refresh()
            if ($brain.HasExited) { throw 'Freefall brain encerrou. Revise a configuracao do modelo.' }
            $socket = New-Object System.Net.Sockets.TcpClient
            try {
                $socket.Connect('127.0.0.1', $port)
                $ready = $true
                break
            } catch { Start-Sleep -Milliseconds 100 }
            finally { $socket.Dispose() }
        }
        if (-not $ready) { throw 'Freefall brain nao respondeu.' }
        # Fail closed if another local process acquired the ephemeral port.
        $owner = Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $port -State Listen -ErrorAction Stop
        if (@($owner).Count -ne 1 -or $owner.OwningProcess -ne $brain.Id) { throw 'Porta nao pertence ao brain iniciado.' }
        Invoke-Native $client $args
    } finally {
        $brain.Refresh()
        if (-not $brain.HasExited) { Stop-Process -Id $brain.Id -ErrorAction SilentlyContinue }
        $brain.Dispose()
    }
}
if ($SelfTest) {
    if ((Quote-Native 'a b') -cne '"a b"') { throw 'Quote spaces failed.' }
    if ((Quote-Native 'a"b') -cne '"a\"b"') { throw 'Quote embedded quote failed.' }
    if ((Quote-Native 'a\') -cne '"a\\"') { throw 'Quote trailing slash failed.' }
    if ((Test-AppName 'cmd.exe') -or (Test-AppName '--private') -or
        (Test-AppName 'a b') -or -not (Test-AppName 'notepad.exe')) { throw 'App policy failed.' }
    $argv = New-PrivateClientArgs 'notepad.exe' 'a"b --mode drive' 'dry-run' 18765
    if ($argv.Count -ne 10 -or $argv[3] -ne 'notepad.exe' -or
        $argv[5] -ne 'dry-run' -or $argv[9] -ne 'a"b --mode drive') { throw 'Private args failed.' }
    $refused = $false
    try { New-PrivateClientArgs 'notepad.exe' 'test' 'drive' 18765 | Out-Null }
    catch { $refused = $true }
    if (-not $refused) { throw 'Drive accepted.' }
    foreach ($name in @('Freefall','TailRemote')) {
        if ($Packages[$name].Hash -notmatch '^[0-9a-f]{64}$') { throw 'Invalid package hash.' }
    }
    Write-Host 'Companion: offline contract checks passed.'
    exit 0
}
$tailDir = Join-Path $env:ProgramFiles 'TailRemote'
$tailCli = Join-Path $tailDir 'tailremote.com'
$tailApp = Join-Path $tailDir 'TailRemote.exe'
while ($true) {
    Write-Host ''
    Write-Host '=== DEVSPACE COMPANION (Windows preview) ==='
    Write-Host '1. Agente por texto (Freefall privado)'
    Write-Host '2. Agente por voz local (Freefall privado)'
    Write-Host '3. TailRemote: abrir painel local'
    Write-Host '4. TailRemote: status'
    Write-Host '5. TailRemote: parar host'
    Write-Host '6. Baixar TailRemote verificado'
    Write-Host '7. Baixar Freefall verificado (preview sem assinatura)'
    Write-Host '0. Sair'
    try {
        switch (Read-Host 'Escolha') {
            '1' { Start-FreefallTask $false }
            '2' { Start-FreefallTask $true }
            '3' {
                Write-Host 'O painel pode iniciar o servidor conforme sua configuracao anterior.'
                Write-Host 'Use apenas Tailscale privado; nunca publique o host pelo Funnel.'
                if ((Read-Host 'Digite ABRIR para continuar') -ceq 'ABRIR') {
                    if (-not (Test-Path -LiteralPath $tailApp -PathType Leaf)) { throw 'TailRemote nao instalado.' }
                    Start-Process -FilePath $tailApp
                }
            }
            '4' { Invoke-Native $tailCli @('status') }
            '5' { Invoke-Native $tailCli @('stop') }
            '6' { if ((Read-Host 'Digite BAIXAR') -ceq 'BAIXAR') { Get-CompanionPackage 'TailRemote' } }
            '7' { if ((Read-Host 'Digite BAIXAR') -ceq 'BAIXAR') { Get-CompanionPackage 'Freefall' } }
            '0' { exit 0 }
            default { Write-Host 'Opcao invalida.' }
        }
    } catch { Write-Host "Falha: $($_.Exception.Message)" }
}
