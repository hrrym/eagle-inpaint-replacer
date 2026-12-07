# Eagle Inpaint Replacer

[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [한국어](README.ko.md)

![Eagle Inpaint Replacer](assets/banner.jpg)

Eagle Inpaint Replacer는 NovelAI V5 인페인팅을 사용해 Eagle 라이브러리의 이미지를 편집하는 Windows 데스크톱 앱입니다. 서로 다른 레이어에 마스크와 밑칠을 그려 후보를 1~4개 생성하고, 마스크 주변의 변경 전후를 비교할 수 있습니다. 후보를 임시 베이스로 사용해 편집을 이어갈 수도 있습니다.

이 프로젝트는 비공식이며 NovelAI(Anlatan) 및 Eagle(OGDesign)과 제휴 관계가 없습니다.

## 설치 및 검증

[릴리스](../../releases)에서 `eagle-inpaint-replacer.exe`와 `SHA256SUMS.txt`를 다운로드하세요. 실행 파일에 서명이 없어 Windows SmartScreen에서 경고가 표시될 수 있습니다. 실행 전 해시가 `SHA256SUMS.txt`의 값과 일치하는지 확인하거나 해당 릴리스 태그의 소스에서 직접 빌드하세요.

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\eagle-inpaint-replacer.exe
```

## 초기 설정 및 편집

1. Eagle을 실행하고 라이브러리를 여세요. 기본 API 주소는 `http://localhost:41595`입니다. 주소가 다르면 **설정**에서 저장한 후 앱을 다시 시작하세요.
2. **설정**에서 `pst-`로 시작하는 NovelAI API 토큰을 Windows 자격 증명 관리자에 저장하고 연결을 테스트하세요. `NAI_API_TOKEN` 환경 변수가 설정되어 있으면 환경 변수가 우선 적용됩니다.
3. **설정**에서 Eagle 라이브러리 밖의 폴더를 찾아 백업 폴더로 확인하세요. 그러면 교체와 실행 취소를 사용할 수 있습니다. 시험 실행은 기본으로 켜져 있습니다.
4. Eagle 폴더를 둘러보거나 검색한 후 이미지를 선택하세요. 마스크를 그리고 필요한 경우 밑칠하세요. 모델, 가이던스 스케일, 샘플러를 선택할 수 있습니다. 앱에서 V5 Full은 1~28단계를 지원합니다. V5 Full Medium은 14단계와 Euler Ancestral을 사용하며 네거티브 프롬프트는 비활성화됩니다.
5. 예상 Anlas를 검토하고 후보를 생성해 비교하세요. Eagle에 저장하려면 **설정**에서 시험 실행을 끄고 **이 후보로 Eagle 이미지 교체**를 선택하세요.

교체하면 Eagle 라이브러리 안의 원본 파일을 덮어씁니다. 라이브러리는 별도로 백업하세요. 앱은 교체 전에 최초 원본을 저장하며 이전 버전을 최대 다섯 개 보관합니다. 교체를 취소하거나 최초 원본으로 복원할 수 있습니다. JPEG 이미지는 적용할 때 다시 압축됩니다.

Anlas 비용은 추정치입니다. 유료 요청을 승인하기 전에 예상 비용과 NovelAI 잔액 및 사용량을 확인하세요. 발생한 요금은 사용자 부담입니다. 유료 생성은 기본으로 꺼져 있습니다. 앱은 잔액, 요청 및 세션별 한도, 승인한 금액을 확인하고 요금을 검토해야 할 때 생성을 잠급니다.

### 키보드 단축키

- `M` 마스크, `B` 밑칠, `I` 또는 Alt + 클릭 스포이트, `E` 지우개.
- `[`와 `]`로 브러시 크기를 변경합니다. 캔버스에서 마우스 휠을 돌리면 커서 위치를 중심으로 확대하거나 축소합니다. Space + 드래그 또는 가운데 버튼 드래그로 이동하고 **맞춤**을 누르면 보기가 초기화됩니다. Ctrl + Z로 현재 레이어의 획을 실행 취소합니다.
- 편집기에서 왼쪽/오른쪽 화살표 또는 `A` / `D`로 이미지 사이를 이동합니다. 후보 미리보기에서 왼쪽/오른쪽 화살표로 후보 변경, Space로 변경 전후 전환, Esc로 닫을 수 있습니다.

## 소스에서 빌드

Windows 10 또는 11, WebView2, 최신 안정 버전 Rust MSVC 도구 체인, Visual Studio Build Tools의 **C++를 사용한 데스크톱 개발** 워크로드가 필요합니다. 저장소 루트에서 실행하세요.

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Set-Location src-tauri
cargo build --release --locked --features tauri/custom-protocol
```

실행 파일은 `src-tauri/target/release/eagle-inpaint-replacer.exe`에 생성됩니다. 코드 및 번역 검증은 [기여 가이드](CONTRIBUTING.md)를 참고하세요. 이 프로젝트는 [MIT 라이선스](LICENSE)로 배포됩니다.
