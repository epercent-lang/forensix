# videorec 인수인계 문서

작성일 2026-12-10. 이 문서는 CCTV·블랙박스 삭제 영상 복구 프로그램 `videorec`을 Claude Code로 이어서 개발하는 사람을 위한 것입니다.

표기 규칙: 직접 확인한 사실에는 근거(커밋, 파일, 실행 결과)를 적었습니다. 확인하지 못한 것은 **[미확인]**으로 표시했습니다. 추측은 적지 않았습니다.

---

## 1. 한눈에 보기

| 항목 | 내용 |
|---|---|
| 목표 | CCTV DVR/NVR 디스크, 블랙박스·카메라 SD카드에서 삭제된 영상 복구 |
| 저장소 | `epercent-lang/forensix`, 폴더 `videorec/` |
| 브랜치 | `claude/project-thread-g7l3tp` (기본 브랜치 `master`에 **미병합**) |
| PR | #1 "블랙박스 SD카드 삭제 영상 복구 도구 (videorec MVP) + 설계 문서", 상태 open (2026-12-10 확인) |
| 마지막 커밋 | `c3b38d8` (2026-11-29, v24) |
| 언어 | Rust (edition 2024), 약 17,800줄 + GUI HTML 951줄 |
| 의존 크레이트 | anyhow, clap, memchr, serde, serde_json, sha2 (그 외 없음) |
| 형태 | CLI + 로컬 웹 GUI. 실행 파일 하나. WebView2 사용 안 함 |
| 최신 배포판 | v24 (`videorec_v24_win64.zip`, `videorec_v24.exe`) |

배포판 번호(v1~v24)는 대화에서 쓰던 이름이고 `Cargo.toml`의 버전은 계속 `0.1.0`입니다. 태그는 없습니다. 버전과 커밋의 대응은 6절 표를 보세요.

## 2. 반드시 지켜야 할 원칙

1. **상용 제품 역설계 금지.** 참고 제품은 SysDev Laboratories의 CCTV Recovery, BlackBox Recovery입니다. myCCTV Recovery EULA 7.1항이 역설계·디컴파일을 금지합니다. 그래서 공개 표준, 논문, 그리고 직접 가진 카드 데이터만으로 독자 구현했습니다. exe를 디컴파일하거나 코드·UI를 복제하지 않습니다.
2. **증거 이미지는 읽기 전용.** 4절의 이미지와 물리 디스크는 수정·이동·삭제하지 않고 외부로 올리지 않습니다. 프로그램은 출력 폴더가 원본과 같은 디스크면 거부합니다(`guard_output`, `src/main.rs`).
3. **카드 안의 실행 파일은 실행하지 않습니다.** 장치1 카드의 `viewer.exe`는 Defender가 Worm:Win32/AutoRun으로 탐지해 격리했습니다.
4. **설정 파일의 비밀번호·Wi-Fi 키는 인용하지 않습니다** (`system.cfg`, `wpa_supplicant.conf`, `setup.ini`의 pass/key/ssid 항목).
5. **사실만, 출처와 함께.** 확인하지 못한 것은 모른다고 적습니다.

## 3. 빌드, 실행, 시험

```bash
cd videorec
cargo build --release                                  # Linux
cargo build --release --target x86_64-pc-windows-gnu   # Windows exe (mingw 필요)
cargo test --release                                   # 단위 시험 26개 (2026-11-29 통과)
```

실행:

```bash
videorec                      # 인자 없으면 GUI (127.0.0.1에 서버를 띄우고 기본 브라우저로 엶)
videorec gui --port N --no-browser
videorec info IMAGE           # 볼륨·파일 시스템 확인
videorec recover IMAGE -o OUT [--scope auto|free|all] [--reference 정상파일] [--vendor ...]
videorec export SESSION.json -o OUT     # 저장한 세션에서 다시 스캔 없이 내보내기
videorec list / extract / dump          # 파일 목록, 꺼내기, 원시 바이트 범위 복사
```

전체 옵션은 `videorec recover --help`와 `videorec/README.md`를 보세요.

평가:

```bash
python3 tools/make_images.py WORK     # 정답이 있는 합성 이미지 생성 (ffmpeg, dosfstools, mtools, exfatprogs 필요)
python3 tools/evaluate.py WORK        # 54항목 PASS (2026-11-29)
```

- HFS+, APFS, JFS, ReiserFS 이미지는 호스트 커널로 만들 수 없어 QEMU로 만들었습니다. 방법은 `tools/vm_fs_images.sh`에 기록돼 있습니다.
- **회귀 비교 스크립트와 기준 바이너리는 남아 있지 않습니다.** 작업용 임시 폴더에만 있었고 저장소에 넣지 않았습니다. 방식은 "이전 커밋으로 만든 바이너리와 새 바이너리를 같은 이미지에 돌려 `report.json`의 항목(kind, 범위, sha256, 프레임 수, 상태, notes)을 비교"였고, `VIDEOREC_STEP_MB=1 VIDEOREC_CACHE_MB=16` 설정으로도 한 번 더 돌렸습니다. 필요하면 다시 만들어야 합니다.
- 합성 시험 이미지(WORK 폴더)도 남아 있지 않습니다. `make_images.py`로 다시 만들 수 있습니다.

GUI 자동 시험은 Playwright로 했습니다. API는 `X-Token` 헤더가 필요하고(주소의 `?t=` 값), 페이지 함수 `loadReport()`, `show(n)`, `pick(item)`, 상태 객체 `st`를 씁니다.

## 4. 실물 표본과 결과

| # | 장치 | 원본 위치 | 형식 | 결과 |
|---|---|---|---|---|
| 1 | G-NET CATCHON 3채널 블랙박스, FW 2.0.7.8 | PC "JS" `E:\Claude\6456.raw` (64GB, FAT32) | `.jdr` 160MiB×361, 미리 할당된 순환 덮어쓰기 | 채널·시각별 복구, 소리 포함. 사용자가 미리보기 소리까지 확인 |
| 2 | Dahua DH-HCVR5216AN-S2 DVR (판매명 ONHD-16) | PC "JS" 물리 디스크 3 (4TB) | DHFS4.1, DHAV 프레임 | DHAV 프레임을 카메라·시각별로 재조립. DHFS 색인 해석은 안 함 |
| 3 | 256GB 블랙박스, 모델 문자열 KING_5CH (제조사 **[미확인]**) | 다른 PC `F:\260914_bb_256\256.raw` | FAT16 100MB + 숨김 ext4, 여러 채널이 섞인 MP4 | 삭제 영상 없음으로 결론(2026-11-11). 채널 분리는 살아 있는 파일 표본으로만 검증 |
| 4 | VG-9000 2채널 블랙박스 (제조사 **[미확인]**) | `E:\Claude\261124.001`, 다른 PC `F:\261124_bb_64g\261124.001` (64GB, FAT32) | AVI: 00dc 전방, 01dc 후방, 02wb PCM 16kHz | 빈 공간 3.19GB에서 영상 335개(ok 134, partial 201). 두 PC 결과 동일 |
| 5 | DJI 카메라 (모델 **[미확인]**) | 다른 PC `F:\261126_512g\261126.001` (512GB, exFAT) | MP4 + `.LRF` | **미해결.** 아래 5절 참고 |

각 장치에서 직접 확인한 형식 세부는 `videorec/README.md`와 소스 머리 주석(`jdr.rs`, `dhav.rs`, `mixcam.rs`, `avimux.rs`)에 있습니다.

PC "JS"의 폴더: exe는 `E:\Claude\videorec\`, 출력은 `E:\Claude\videorec_out\` (기존 출력 폴더는 지우지 않습니다). 실행 중인 exe는 잠기므로 `videorec_vN.exe`처럼 새 이름으로 넣었습니다.

## 5. 열려 있는 문제

1. **DJI 카드에서 삭제 영상이 거의 안 나옴 (원인 미확인).** v23으로 511.9GB를 끝까지 읽었지만 영상은 2개뿐이었습니다(H.264 1080p 19프레임, MPEG-4 640x360 1317프레임). 설정 정보(SPS/PPS)가 없는 프레임 묶음 41개가 버려졌습니다(`report.json`의 `video_chains_without_parameter_sets`). v24에서 살아 있는 파일의 설정 정보 자동 참조, 빈 영역 비율, 묶음 위치 기록을 넣었지만 **실제 DJI 이미지로 v24를 돌린 결과는 받지 못했습니다.** 받았던 표본 두 개는 영상 데이터가 없었습니다(하나는 전부 0, 하나는 파티션 표만). 카드가 포맷 때 전체 지워졌는지는 모릅니다.
2. **다른 PC에서 결과 화면 미리보기 실패 (원인 미확인).** "Failed to fetch"가 뜨고 썸네일이 전부 실패했습니다. 같은 보고서로 PC "JS"와 자동 시험에서는 정상이었습니다.
3. **v20, v21에서 저장 단계가 멈춘 것처럼 보임 (원인 미확정).** v22(미리 읽기 + 프레임 단위 진행 표시)에서는 끝까지 갔습니다. 프레임별 읽기 지연이 원인이었는지는 확정하지 못했습니다.
4. **VG-9000 이미지 "전체" 범위 스캔은 하지 않았습니다.** 빈 공간만 검사한 결과입니다.
5. **장치3 채널 분리(`mixcam`)는 실제 삭제 조각으로 검증하지 못했습니다.** 소리 코덱도 미확인이라 소리가 없습니다. 카메라 1의 첫 표본이 채움 데이터라 처음 약 1초는 복호되지 않습니다.
6. **exFAT 삭제 파일 처리 품질은 실물로 검증하지 못했습니다.**

## 6. 하지 않은 것 (실물 디스크가 있어야 함)

2026-11-11에 실물 입수 후로 미루기로 정한 항목입니다.

- Hikvision 파일 시스템, WFS, Dahua DHFS 색인 해석 (공개 자료 조사는 `docs/video-recovery/CCTV_FS_SOURCES.md`)
- Dahua 소리, ADPCM / G.711 소리
- Mac에서 실제로 지운 HFS+ / APFS 이미지 검증 (합성 이미지로만 검증)
- XFS, Btrfs, JFS, ReiserFS도 합성 이미지로만 검증했습니다. ext4는 장치3에서 실물 확인.
- 문서·사진 등 일반 파일 복구는 별도 프로젝트로 하기로 했습니다.

상용 제품과의 기능 비교는 `docs/video-recovery/FEATURE_PARITY.md`에 있습니다.

## 7. 코드 지도

| 파일 | 역할 |
|---|---|
| `main.rs` | CLI 정의, `recover` 전체 흐름, 보고서 요약 |
| `io.rs` | 원본 열기(이미지, `\\.\PhysicalDriveN`), 블록 캐시, 파티션(MBR/GPT)·볼륨 찾기 |
| `fs.rs` | FAT/exFAT와 파일 시스템 공통 진입점 `analyze` |
| `ntfs.rs` `ext4.rs` `xfs.rs` `btrfs.rs` `hfsplus.rs` `apfs.rs` `jfs.rs` `reiser.rs` | 파일 시스템별 살아 있는 파일, 할당 영역, 삭제 파일 |
| `multi.rs` | 컨테이너·H.264/H.265·MJPEG·MPEG 검사를 원본 한 번 읽기로 묶음 |
| `container.rs` `mp4.rs` `avi.rs` `mp4fix.rs` | MP4/AVI 찾기·검증·쓰기, 잘린 MP4 살리기 |
| `stream.rs` `codec.rs` | H.264/H.265 프레임 카빙, SPS/PPS 해석과 설정 고르기 |
| `mjpeg.rs` `mj2k.rs` `mpeg4v.rs` `mpeg12.rs` | 그 외 코덱 카빙 |
| `jdr.rs` | G-NET `.jdr` 해석, 그리고 녹화기 형식 공통의 클립 쓰기(`write_clips`) |
| `dhav.rs` `recorder.rs` | Dahua DHAV 프레임, 녹화기 디스크 감지 |
| `mixcam.rs` | 여러 채널이 섞인 MP4 채널 분리 (장치3) |
| `avimux.rs` | 여러 카메라 AVI 청크 분리 (장치4) |
| `session.rs` `report.rs` | 세션 저장, `report.json` / `report.csv` |
| `gui.rs` `gui.html` `preview.rs` | 로컬 HTTP 서버, 화면, 썸네일·미리보기 |
| `progress.rs` `ranges.rs` | 진행 표시·중지, 구간 집합 |

녹화기 형식을 새로 넣을 때의 틀: 스캐너가 `Vec<jdr::Chunk>`(오프셋, 크기, 채널, 종류, 형식, 시각, `Origin`)를 돌려주고 `jdr::write_clips`가 클립을 씁니다. `main.rs`의 `Vendor` 열거형과 "dvr", "avi", "mix" 단계를 따라 추가하면 됩니다.

설계 배경은 `docs/video-recovery/DESIGN.md`에 있습니다.

## 8. 배포판과 커밋

| 배포판 | 커밋 | 내용 |
|---|---|---|
| v9 | `56bf6b2` | Dahua DHAV 재조립 |
| v10 | `3c8a591` | ext2/3/4 |
| v11 | `30b957a` | 한 번 읽기 구조 |
| v12 | `1e483cb` | MPEG-1/2, `--volume` |
| v14 | `8145226` | HFS+, APFS, JFS, ReiserFS |
| v19 | `2796a6f` | 섞인 MP4 채널 분리 (mixcam) |
| v20 | `2cb5b59` | 여러 카메라 AVI 분리 (avimux) |
| v21~v23 | `82c3cd7`, `978614c`, `4c99547` | 저장 단계 진행 표시, 미리 읽기, AVI 소리 표시 |
| v24 | `c3b38d8` | 살아 있는 파일의 설정 정보 자동 참조, 빈 영역·설정 없는 묶음 보고, GUI 정상 파일 입력란 |

표에 없는 배포판의 정확한 커밋은 기록해 두지 않았습니다. `git log`의 순서로 확인하세요.

배포 zip 만드는 법: 이전 배포 폴더를 복사해 `videorec.exe`와 `README.md`를 바꾸고 `사용법.txt`의 버전 문구를 고친 뒤 압축했습니다. 폴더 구성은 `videorec.exe`, `README.md`, `사용법.txt`, `run_as_admin.bat`, `fs_info.bat`, `sample_dump.bat`입니다. **이 배치 파일과 `사용법.txt`는 저장소에 없고 zip 안에만 있습니다.** `videorec_v24_win64.zip`을 풀어서 쓰세요.

## 9. 관련 자산: 궁구미 데이터 복구 엔진 (Go)

사장님이 만들던 Go 엔진이 PC "JS"의 `E:\AI 프로젝트\Recovery\File\gr_v0.3.1`에 있습니다(zip으로 v0.3.1, v0.4.1). 읽기만 했습니다. 영상 관련은 `gr/repair/mp4.go`, `gr/carve/formats.go`입니다. 언어가 달라 코드를 가져오지는 않았고, "moov가 살아 있고 뒤가 잘린 MP4를 소리·시간 정보를 유지한 채 살리기" 아이디어만 `src/mp4fix.rs`로 구현했습니다(커밋 `95424bf`).

## 10. 이어서 시작하는 순서

1. 저장소를 받고 `claude/project-thread-g7l3tp` 브랜치를 체크아웃합니다. PR #1을 병합할지 먼저 정하세요.
2. `cargo test --release`와 `tools/make_images.py` + `tools/evaluate.py`로 현재 상태를 확인합니다.
3. 이 문서, `videorec/README.md`, `docs/video-recovery/` 세 문서를 읽습니다.
4. 5절 1번(DJI)부터 보려면 다른 PC에서 v24로 `261126.001`을 다시 스캔한 `report.json`이 필요합니다. 같은 카메라의 정상 MP4가 있으면 `--reference`로 넣습니다.

## 추가: v25 ~ v38 (2026-12-23, 장치6 32GB 블랙박스 작업)

이 문서의 위쪽은 v24 기준이다. 그 뒤 바뀐 것만 적는다. 자세한 동작은 `videorec/README.md`의 v25 이후 절을 본다.

- v25~v29: 남아 있는 파일 안에서 찾은 항목에 원래 파일 이름 부여, 결과 화면 날짜별/폴더별 전환, 로그(`videorec_log.txt`), 범위 "전체"일 때 남아 있는 영상 파일을 FAT 사슬대로 복사(`fs_live_file`), 출력 이름 앞에 `YYYYMMDD_hhmmss_`, moov 뒤 제조사 박스(IDIT, gps 등) 허용, fps는 stts 전체 평균.
- v30: 카빙한 조각에 삭제 기록의 이름과 시각을 붙이지 않는다(머리가 그 자리에 남아 있을 때만). 자리가 재사용된 카드에서 날짜가 틀리게 붙던 문제.
- v31: 스캔 중 남은 색인(moov, 뒤의 IDIT 시각 포함)을 모으고, 조각의 프레임 크기 열이 색인과 맞으면 그 시각을 붙인다(`container::INDEXES`, `stream::FRAME_SIZES`).
- v32~v35: `src/reindex.rs`. 색인의 프레임 위치·크기를 지도로 삼아 클러스터를 하나씩 찾아 삭제된 녹화를 통째로 다시 짠다(kind `carved_indexed`, 이름 `rec_…`). v34부터 소리(IMA ADPCM `ms\0\x11` → PCM 모노), 겹치는 조각 제거.
- v35~v38: `src/osd.rs`. ffmpeg가 있으면(환경변수 `VIDEOREC_FFMPEG`, exe 옆, PATH, `C:\ffmpeg\bin`) 날짜 없는 조각의 화면에 찍힌 날짜를 읽는다. 숫자 모양은 같은 스캔에서 시각을 아는 녹화로 배운다. 디버그는 `VIDEOREC_OSD_DEBUG=1`.

장치6 원본(32GB, FAT32 64KB 클러스터, 전방·후방 동시 기록)에서 v38 결과: 삭제된 녹화 150개 재구성(소리 포함), 남은 조각 31개 중 20개에 시각(17개는 화면에서 읽음, 손 판독과 전부 일치).

알려진 한계: 재구성은 볼륨의 클러스터 크기를 아는 경우만. 소리는 2채널을 1채널로 합침. 화면 날짜는 색 있는 글씨와 `YYYY?MM?DD hh?mm?ss` 배치만 읽음(흰 글씨 불가). 키프레임 가운데 클러스터는 위치로 넣는 경우가 있어 일부 프레임이 깨질 수 있음(노트에 표시).
