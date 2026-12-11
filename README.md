# 🐧 direct-screenshot 📸

<p align="center">
  <img src="screenshot.png" width="384" alt="Main Logo" />
</p>

리눅스 환경에서 간편하게 스크린샷을 찍을 수 있도록 합니다.

*Enables to easily take screenshots in a Linux environment.*

## 사용 방법 3줄 요약

1. `PrtSrc` 키를 누릅니다.
2. 마우스로 캡쳐 영역을 드래그합니다.
3. 붙여넣고 싶은 곳에 `Ctrl+V`로 붙여넣습니다.

## Features

- Wine 환경의 카카오톡 채팅창에도 스크린샷을 `Ctrl+V`로 바로 붙여넣을 수 있습니다.
- `Ubuntu 26.04` 이후로 불편해진 기본 스크린샷 앱에 비해 빠른 사용 경험을 제공합니다.
- 색상 필터를 배제한 원본 화면을 캡쳐합니다.
- 우분투 네이티브 스타일 GUI를 지원합니다.
- 다양한 캡쳐 옵션을 단축키에 매핑할 수 있습니다.

## Why This Project?

스크린샷이라는 도구의 본질에만 충실하도록 꼭 필요한 기능만 제대로 구현하여 최소한의 리소스로 빠르게 동작하는 구현을 추구합니다.

Ubuntu 환경에서 클립보드에 복사한 PNG 이미지는 Wine 환경의 카카오톡에 붙여넣지 못하는 이슈가 존재합니다. [copy2bmp](https://github.com/kmbzn/copy2bmp)가 PNG와 BMP 형식을 제공하여 카카오톡 채팅창에도 직접 붙여넣을 수 있도록 합니다.

`Ubuntu 26.04`의 기본 스크린샷 앱은 화면 영역 범위를 지정한 후 촬영 버튼 UI를 한 번 더 클릭해야 합니다. 우리 프로그램은 마우스를 떼자마자 바로 클립보드에 복사하며, Wayland와 X11을 모두 지원합니다.

또한 Rust로 작성되어 빠른 실행 속도를 보장합니다.

## Prerequisites

빌드에는 `Rust 1.89` 이상과 GTK3 개발 패키지가 필요합니다. 실행 시 GTK3, copy2bmp와 데스크톱 캡처 서비스가 필요합니다. copy2bmp는 X11 디스플레이가 필요하므로 Wayland에서는 XWayland가 실행되어야 합니다. GNOME Wayland에서 활성 창 좌표를 읽을 때는 `computer-use-linux`를 사용합니다.

```bash
sudo apt update
sudo apt install gnome-screenshot libgtk-3-dev pkg-config
cargo install --git https://github.com/kmbzn/copy2bmp.git
```

`copy2bmp`는 `~/.local/bin/copy2bmp` 또는 `PATH`에서 찾습니다. Cargo 기본 설치 경로인 `~/.cargo/bin`을 `PATH`에 포함해 주세요.

## How to Run

```bash
cargo build --release --locked
install -D target/release/direct-screenshot ~/.local/bin/direct-screenshot
~/.local/bin/direct-screenshot --install-launcher
~/.local/bin/direct-screenshot
```

<p align="center">
  <img src="ui.png" width="512" alt="UI" />
</p>

- 설정 창 하단의 **단축키 설정** 영역에서 원하는 동작을 지정한 뒤 **단축키 설정 적용** 버튼을 누르면 GNOME 단축키에 즉시 등록됩니다.

## Usage & CLI Options

터미널에서 다양한 옵션을 사용할 수 있습니다.

```bash
usage: direct-screenshot [-h] [-i] [-a] [-w] [-s] [--no-clipboard] [--no-save] [-f PATH]

옵션 안내.
  -h, --help            도움말 표시 및 종료
  -i, --interactive     대화형 GUI 설정창 실행 (아무 옵션이 없을 때 기본값)
  -a, --area            마우스 드래그로 영역을 지정해 캡처
  -w, --window          특정 윈도우 선택 캡처
  -s, --screen          전체 화면 즉시 캡처
  -f PATH, --file PATH  지정한 PATH 경로에 스크린샷 직접 저장
  --no-clipboard        클립보드로 이미지 복사하지 않음 (파일 저장만 수행)
  --no-save             스크린샷 폴더에 파일로 저장하지 않음 (클립보드 복사만 수행)
```

## Environment & Specifications

| Component | Version / Specification
| - | -
| **OS** | `Ubuntu 26.04 LTS`
| **Desktop** | `GNOME 50`
| **Wine** | `Wine 11.0`
| **Language** | Rust |

## License

This project is licensed under the **GNU General Public License v2.0 (GPL 2.0)** - see the [LICENSE](LICENSE) file for details.

Created by **[kmbzn](https://kmbzn.com)**

If this tool saved your time, **please give it a ⭐!**