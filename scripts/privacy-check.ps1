# 커밋 전 개인정보 점검. 인덱스(커밋될 내용)에서 이 PC의 사용자 SID·계정 경로·호스트 이름과, 실제 형식의
# 도메인 SID·개인 웹메일 주소를 찾는다. 비교할 값은 실행할 때 이 PC에서 읽고 저장소에 두지 않으며, 찾은 값은
# 출력하지 않고 종류·파일·개수만 출력한다. 하나라도 있으면 종료 코드 1이다(.git/hooks/pre-commit이 부른다).
# 시험용 합성 SID(S-1-5-21-1-2-3-1001처럼 짧은 하위 권한, 1111111111-2222222222처럼 한 숫자만 반복한 하위 권한)는
# 걸리지 않는다. 계정 경로는 끝 구분자 없이 단어 경계로 찾는다(뒤에 구분자·따옴표·공백·줄 끝이 와도 잡고, 더 긴
# 이름의 앞부분은 잡지 않는다). 비교 이름은 로그인 이름과 USERPROFILE의 마지막 폴더 이름이다.
# shortcut: -I는 UTF-16·NUL 포함 파일을 건너뛴다. 그런 텍스트 파일을 추적하게 되면 인코딩을 바꿔 검사한다.
#Requires -Version 7
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Set-Location (git rev-parse --show-toplevel)
$id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
$names = @($id.Name.Split('\')[-1])
if ($env:USERPROFILE) { $leaf = Split-Path $env:USERPROFILE -Leaf; if ($leaf) { $names += $leaf } }
$paths = foreach ($n in @($names | Sort-Object -Unique)) {
    foreach ($p in "Users\$n", "Users/$n", "Users\\$n") {
        @{ Kind = 'account-path'; Mode = '-F'; Value = $p; Word = $true }
    }
}
$checks = @(
    @{ Kind = 'user-sid'; Mode = '-F'; Value = $id.User.Value }
) + @($paths) + @(
    @{ Kind = 'host-name'; Mode = '-F'; Value = $env:COMPUTERNAME; Word = $true }
    @{ Kind = 'domain-sid'; Mode = '-E'; Value = 'S-1-5-21-[0-9]{6,}-[0-9]{6,}-[0-9]{6,}' }
    @{ Kind = 'webmail'; Mode = '-E'; Value = '[A-Za-z0-9._%+-]+@(gmail|naver|daum|hanmail|kakao|outlook|hotmail|live|yahoo|icloud|proton)\.[A-Za-z.]+' }
)
$found = 0
foreach ($c in $checks) {
    if (-not $c.Value) { continue }
    $flags = @('grep', '--cached', '-I', '-i', '-o', $c.Mode)
    if ($c.ContainsKey('Word')) { $flags += '-w' }
    $hits = @(git @flags -e $c.Value) | Where-Object { $_ } | ForEach-Object {
        $at = $_.IndexOf(':')
        [pscustomobject]@{ File = $_.Substring(0, $at); Match = $_.Substring($at + 1) }
    }
    if ($c.Kind -eq 'domain-sid') {
        $hits = @($hits | Where-Object { $_.Match.Split('-')[4..6] -notmatch '^(\d)\1+$' })
    }
    foreach ($g in @($hits | Group-Object File)) {
        Write-Output "privacy-check: $($c.Kind) $($g.Name) x$($g.Count)"
        $found++
    }
}
if ($found) {
    Write-Output 'privacy-check: personal data found in staged content; remove it or move it to .local/ or artifacts/.'
    exit 1
}
