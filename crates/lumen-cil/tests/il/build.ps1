param(
  [string]$Work = $(Join-Path ([IO.Path]::GetTempPath()) 'lumen-cil-il'),
  [string]$Runtimelab = 'D:\Sources\runtimelab',
  [string]$Ilasm = $(Get-ChildItem (Join-Path $env:USERPROFILE '.nuget\packages\runtime.win-x64.microsoft.netcore.ilasm') -Recurse -Filter ilasm.exe | Select-Object -First 1 -ExpandProperty FullName),
  [string]$Filter = '*',
  [int]$Parallel = 6
)
# Builds every manifest entry into <Work>\<id>\t.exe (or t.dll) plus runtimeconfig, runs it on CoreCLR and
# checks for exit code 100. "cs" entries are vendored C# (bringup/); "il" entries are read from a runtimelab checkout.
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
New-Item -ItemType Directory -Force $Work | Out-Null
$proj = Join-Path $here '..\corpus\Prog.csproj' | Resolve-Path
$projDir = Join-Path $Work 'proj'; New-Item -ItemType Directory -Force $projDir | Out-Null
Copy-Item $proj (Join-Path $projDir 'Prog.csproj') -Force
dotnet restore (Join-Path $projDir 'Prog.csproj') --nologo -v q | Out-Null
$rc = '{"runtimeOptions":{"tfm":"net11.0","framework":{"name":"Microsoft.NETCore.App","version":"11.0.0"},"configProperties":{"System.Globalization.Invariant":true}}}'
$entries = Get-Content (Join-Path $here 'manifest.txt') | Where-Object { $_ -and -not $_.StartsWith('#') } | Where-Object { $_ -like "*$Filter*" }
$results = $entries | ForEach-Object -ThrottleLimit $Parallel -Parallel {
  $e = $_ -split '\|'
  $kind = $e[0]; $path = $e[1]
  $id = ($kind + '_' + $path.Replace('/', '_').Replace('\', '_')) -replace '\.(cs|il)$', ''
  $dir = Join-Path $using:Work $id; New-Item -ItemType Directory -Force $dir | Out-Null
  if ($kind -eq 'cs') {
    $entry = Join-Path $dir 'Entry.cs'
    Set-Content $entry "public static class LumenEntry { public static int Main() => $($e[2]).TestEntryPoint(); }"
    $src = Join-Path $using:here "bringup\$path"; $src2 = Join-Path $using:here 'shim\Xunit.cs'
    $log = & dotnet build (Join-Path $using:projDir 'Prog.csproj') -c Release --no-restore --nologo -v q "-p:Src=$src" "-p:Src2=$src2" "-p:Src3=$entry" -p:AssemblyName=t "-p:OutDir=$dir\" "-p:IntermediateOutputPath=$dir\obj\" -p:Optimize=false 2>&1
    if ($LASTEXITCODE -ne 0) { return [pscustomobject]@{ Id = $id; Ok = $false; Why = 'build' } }
    $bin = Join-Path $dir 't.dll'
  } else {
    $bin = Join-Path $dir 't.exe'
    & $using:Ilasm /exe /quiet /nologo "/output=$bin" (Join-Path $using:Runtimelab "src\tests\JIT\IL_Conformance\$path") *> $null
    if (-not (Test-Path $bin)) { return [pscustomobject]@{ Id = $id; Ok = $false; Why = 'ilasm' } }
    Set-Content (Join-Path $dir 't.runtimeconfig.json') $using:rc
  }
  $p = Start-Process dotnet -ArgumentList "`"$bin`"" -PassThru -NoNewWindow -RedirectStandardOutput (Join-Path $dir 'stdout.txt') -RedirectStandardError (Join-Path $dir 'stderr.txt')
  if (-not $p.WaitForExit(30000)) { $p.Kill(); return [pscustomobject]@{ Id = $id; Ok = $false; Why = 'timeout' } }
  [pscustomobject]@{ Id = $id; Ok = ($p.ExitCode -eq 100); Why = "exit $($p.ExitCode)" }
}
$bad = $results | Where-Object { -not $_.Ok }
"{0} tests, {1} failed" -f @($results).Count, @($bad).Count
$bad | ForEach-Object { "FAIL $($_.Id): $($_.Why)" }