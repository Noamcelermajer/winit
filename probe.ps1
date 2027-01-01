"acp/oemcp: " + (Get-ItemProperty HKLM:\SYSTEM\CurrentControlSet\Control\Nls\CodePage | Select-Object ACP, OEMCP, '437', '850', '1252', '936' | Out-String).Trim()
"nls files: " + ((Get-ChildItem C:\Windows\System32\c_*.nls).Name -join ' ')
"now: " + (chcp.com)
foreach ($c in 437, 850, 858, 1252, 1250, 1251, 28591, 20127, 936, 932, 65001) {
  try { $o = chcp.com $c 2>&1 } catch { $o = "$_" }
  "chcp $c -> exit $LASTEXITCODE : $o : now $(chcp.com)"
}
try { "GetEncoding 437: " + [Text.Encoding]::GetEncoding(437).WebName } catch { "GetEncoding 437: $_" }
