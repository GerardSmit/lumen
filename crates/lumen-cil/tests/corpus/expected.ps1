param(
  [string]$Area = '*',
  [string]$Name = '*',
  [string]$Work = $(Join-Path ([IO.Path]::GetTempPath()) 'lumen-cil-corpus'),
  [int]$Parallel = 4
)
$ErrorActionPreference = 'Stop'
$root = Join-Path $PSScriptRoot '..\cs' | Resolve-Path
$proj = Join-Path $PSScriptRoot 'Prog.csproj'
New-Item -ItemType Directory -Force $Work | Out-Null
$projDir = Join-Path $Work 'proj'
New-Item -ItemType Directory -Force $projDir | Out-Null
Copy-Item $proj (Join-Path $projDir 'Prog.csproj') -Force
dotnet restore (Join-Path $projDir 'Prog.csproj') --nologo -v q | Out-Null

$files = Get-ChildItem $root -Recurse -Filter *.cs |
  Where-Object { $_.Directory.Name -like $Area -and $_.BaseName -like $Name -and $_.FullName -notmatch '\\(obj|bin)\\' }

$results = $files | ForEach-Object -ThrottleLimit $Parallel -Parallel {
  $f = $_
  $work = $using:Work; $projDir = $using:projDir
  $id = "$($f.Directory.Name)_$($f.BaseName)"
  $out = Join-Path $work "bin\$id"
  $obj = Join-Path $work "obj\$id\"
  $first = (Get-Content $f.FullName -TotalCount 1)
  $features = @()
  $env:DOTNET_RuntimeAsync = $null
  $ra = $first -match '^// features: runtime-async'
  if ($ra) { $features = @('-p:Features=runtime-async=on', '-p:EnablePreviewFeatures=true') }
  $log = & dotnet build (Join-Path $projDir 'Prog.csproj') -c Release --no-restore --nologo -v q `
    "-p:Src=$($f.FullName)" "-p:AssemblyName=$($f.BaseName)" "-p:OutDir=$out\" "-p:IntermediateOutputPath=$obj" @features 2>&1
  if ($LASTEXITCODE -ne 0) { return [pscustomobject]@{ Id = $id; Ok = $false; Why = "build: " + (($log | Where-Object { $_ -match "error" } | Select-Object -First 3) -join "`n") } }
  $psi = [Diagnostics.ProcessStartInfo]::new('dotnet', "`"$out\$($f.BaseName).dll`"")
  $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
  $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
  if ($ra) { $psi.Environment['DOTNET_RuntimeAsync'] = '1' }
  $p = [Diagnostics.Process]::Start($psi)
  $so = $p.StandardOutput.ReadToEndAsync()
  $se = $p.StandardError.ReadToEndAsync()
  if (-not $p.WaitForExit(60000)) { $p.Kill(); return [pscustomobject]@{ Id = $id; Ok = $false; Why = 'timeout' } }
  $text = $so.Result.Replace("`r`n", "`n")
  if ($p.ExitCode -ne 0) { return [pscustomobject]@{ Id = $id; Ok = $false; Why = "exit $($p.ExitCode): " + $se.Result.Substring(0, [Math]::Min(300, $se.Result.Length)) } }
  [IO.File]::WriteAllText([IO.Path]::ChangeExtension($f.FullName, '.out'), $text, [Text.UTF8Encoding]::new($false))
  [pscustomobject]@{ Id = $id; Ok = $true; Why = '' }
}
$bad = $results | Where-Object { -not $_.Ok }
"{0} programs, {1} failed" -f @($results).Count, @($bad).Count
$bad | ForEach-Object { "FAIL $($_.Id): $($_.Why)" }
