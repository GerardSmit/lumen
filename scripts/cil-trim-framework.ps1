param(
    [string]$Rid = "win-x64",
    [string]$Out = "",
    [string[]]$ScriptAssemblies = @()
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$project = Join-Path $root "crates/lumen-cil/framework/trim/Trim.csproj"
if (-not $Out) { $Out = Join-Path $root "target/cil-framework-trimmed" }
$work = Join-Path ([IO.Path]::GetTempPath()) ("lumen-cil-trim-" + [Guid]::NewGuid().ToString("N"))
$publish = Join-Path $work "publish"
$props = @("-p:Rid=$Rid")
if ($ScriptAssemblies.Count -gt 0) { $props += "-p:ScriptAssemblies=" + (($ScriptAssemblies | ForEach-Object { (Resolve-Path $_).Path }) -join ";") }
dotnet publish $project -c Release -o $publish --nologo -v:q @props
if ($LASTEXITCODE -ne 0) { throw "dotnet publish failed" }
New-Item -ItemType Directory -Force $Out | Out-Null
$managed = 0
foreach ($dll in Get-ChildItem $publish -Filter *.dll) {
    try { [Reflection.AssemblyName]::GetAssemblyName($dll.FullName) | Out-Null } catch { continue }
    Copy-Item $dll.FullName (Join-Path $Out $dll.Name) -Force
    $managed++
}
$size = (Get-ChildItem $Out -Filter *.dll | Measure-Object Length -Sum).Sum
"{0} managed assemblies, {1:N0} bytes in {2}" -f $managed, $size, $Out
Remove-Item (Join-Path $work "publish") -Recurse -Force -ErrorAction SilentlyContinue

