# Автообновление Spotifast на LG webOS 3.5 через Android Termux (без root)

Скрипт `termux-webos-update.sh` работает на обычном Android-телефоне без root и с телевизором в **Developer Mode** без root:
- проверяет последний `.ipk` в GitHub Releases (`Dizhuen/spotifast`) по SHA-256 (не тратит трафик, если обновлений нет);
- сам скачивает, проверяет контрольную сумму и устанавливает `.ipk` на ТВ по Wi-Fi через SSH порт `9922`;
- автоматически **продлевает таймер Developer Mode** на ТВ, чтобы приложение не удалялось;
- создаёт ярлык для **Termux:Widget** (обновление в 1 касание с рабочего стола) и умеет работать в фоне по расписанию (`cronie`).

## 1. Установка в Termux (1 раз)

Открой **Termux** (рекомендуется версия из F-Droid / GitHub) и выполни:

```bash
pkg update -y && pkg install -y curl jq openssh
curl -fsSL https://raw.githubusercontent.com/Dizhuen/spotifast/webos-3.5-port/scripts/termux-webos-update.sh -o ~/termux-webos-update.sh
chmod +x ~/termux-webos-update.sh
```

## 2. Подключение к телевизору (1 раз)

1. На телевизоре открой **Developer Mode** и включи **Key Server → ON**.
2. В Termux запусти:

```bash
bash ~/termux-webos-update.sh --setup
```

Введи IP телевизора и 6-символьный `Passphrase` с экрана ТВ — скрипт сам скачает ключ, проверит SSH и сохранит настройки. После этого **Key Server** на ТВ можно выключить.

## 3. Автоматическое обновление

- **Фоновая автопроверка каждые 30 минут**:
  ```bash
  bash ~/termux-webos-update.sh --install-cron
  ```
  Чтобы `crond` запускался сам после перезагрузки телефона, можно поставить **Termux:Boot** (скрипт автозапуска уже создан в `~/.termux/boot/start-spotifast-updater.sh`).
- **Обновление вручную (1 командой)**:
  ```bash
  bash ~/termux-webos-update.sh
  ```
  (или с `--force` для принудительной переустановки).
- **Обновление с рабочего стола телефона**: установи **Termux:Widget** и добавь виджет на экран — ярлык `Обновить Spotifast.sh` уже готов.
