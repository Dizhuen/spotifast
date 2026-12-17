#!/data/data/com.termux/files/usr/bin/bash
# Автоматическое обновление Spotifast (.ipk) на LG webOS 3.5 (Developer Mode, без root) из Android Termux.
# Репозиторий: https://github.com/Dizhuen/spotifast
#
# Использование:
#   bash termux-webos-update.sh --setup           # Первичная настройка (IP ТВ + ключ Developer Mode)
#   bash termux-webos-update.sh                   # Проверить и установить обновление, если вышло новое
#   bash termux-webos-update.sh --force           # Принудительно переустановить последний .ipk
#   bash termux-webos-update.sh --install-cron [N] # Включить фоновую автопроверку каждые N минут (по умолчанию 5)
#   bash termux-webos-update.sh --status          # Показать статус crond, crontab и последние строки лога

set -euo pipefail

export PATH="/data/data/com.termux/files/usr/bin:${PATH}"

REPO="Dizhuen/spotifast"
APP_ID="rocks.spotifast.app"
CONFIG_DIR="${HOME}/.config/spotifast-webos"
CONFIG_FILE="${CONFIG_DIR}/config"
SSH_KEY="${CONFIG_DIR}/webos_rsa"
STATE_FILE="${CONFIG_DIR}/last_installed.sha256"
RENEW_TS_FILE="${CONFIG_DIR}/last_renew.ts"
LOCK_DIR="${CONFIG_DIR}/update.lock"
TMP_DIR="${TMPDIR:-${HOME}/.cache/spotifast-webos}"
LOG_FILE="${CONFIG_DIR}/update.log"

SSH_OPTS=(
  -p 9922
  -i "${SSH_KEY}"
  -o BatchMode=yes
  -o ConnectTimeout=5
  -o StrictHostKeyChecking=no
  -o UserKnownHostsFile=/dev/null
  -o HostKeyAlgorithms=+ssh-rsa
  -o PubkeyAcceptedAlgorithms=+ssh-rsa
  -o LogLevel=ERROR
)

log() {
  local ts
  ts="$(date '+%Y-%m-%d %H:%M:%S')"
  printf '[%s] %s\n' "$ts" "$*" | tee -a "${LOG_FILE}"
  if [ -f "${LOG_FILE}" ] && [ "$(wc -l < "${LOG_FILE}")" -gt 250 ]; then
    tail -n 200 "${LOG_FILE}" > "${LOG_FILE}.tmp" && mv "${LOG_FILE}.tmp" "${LOG_FILE}"
  fi
}

notify() {
  local title="$1"
  local body="$2"
  if command -v termux-notification >/dev/null 2>&1; then
    termux-notification --id spotifast-webos --title "$title" --content "$body" >/dev/null 2>&1 || true
  fi
}

require_deps() {
  local missing=()
  for bin in curl jq ssh ssh-keygen sha256sum; do
    if ! command -v "$bin" >/dev/null 2>&1; then
      missing+=("$bin")
    fi
  done
  if [ "${#missing[@]}" -gt 0 ]; then
    echo "Не найдены утилиты: ${missing[*]}"
    echo "Устанавливаю пакеты Termux (curl, jq, openssh)..."
    pkg update -y >/dev/null 2>&1 || true
    pkg install -y curl jq openssh
  fi
}

do_setup() {
  mkdir -p "${CONFIG_DIR}" "${TMP_DIR}"
  require_deps

  echo "=== Настройка автообновления Spotifast для LG webOS 3.5 (Developer Mode) ==="
  echo "1) Открой приложение «Developer Mode» на телевизоре."
  echo "2) Включи переключатель «Key Server» (ON)."
  echo "3) Посмотри IP-адрес телевизора и Passphrase на экране ТВ."
  echo ""

  local tv_ip passphrase
  read -r -p "IP-адрес телевизора (например 192.168.1.50): " tv_ip
  tv_ip="$(echo "${tv_ip}" | tr -d '[:space:]')"
  if [ -z "${tv_ip}" ]; then
    echo "Ошибка: IP-адрес не указан."
    exit 1
  fi

  read -r -p "Passphrase из Developer Mode (6 символов, регистр важен): " passphrase
  passphrase="$(echo "${passphrase}" | tr -d '[:space:]')"

  echo "Скачиваю SSH-ключ с http://${tv_ip}:9991/webos_rsa ..."
  if ! curl -fsS --connect-timeout 6 "http://${tv_ip}:9991/webos_rsa" -o "${SSH_KEY}"; then
    echo "Не удалось скачать ключ. Проверь IP телевизора и что «Key Server» включён (ON)."
    exit 1
  fi
  chmod 600 "${SSH_KEY}"

  if [ -n "${passphrase}" ]; then
    echo "Снимаю парольную фразу с локальной копии ключа (для фонового автообновления без ввода пароля)..."
    if ! ssh-keygen -p -P "${passphrase}" -N "" -f "${SSH_KEY}" >/dev/null 2>&1; then
      echo "Ошибка: неверный Passphrase или формат ключа. Попробуй снова."
      rm -f "${SSH_KEY}"
      exit 1
    fi
  fi

  echo "Проверяю SSH-подключение к ТВ (${tv_ip}:9922)..."
  if ! ssh "${SSH_OPTS[@]}" "prisoner@${tv_ip}" "echo ok" >/dev/null 2>&1; then
    echo "Не удалось подключиться по SSH к prisoner@${tv_ip}:9922."
    echo "Проверь, что Developer Mode включён и телефон в той же Wi-Fi сети."
    exit 1
  fi

  cat > "${CONFIG_FILE}" <<EOF
TV_IP="${tv_ip}"
EOF
  chmod 600 "${CONFIG_FILE}"

  # Создать ярлык для Termux:Widget (если установлен)
  mkdir -p "${HOME}/.shortcuts"
  local script_abs
  script_abs="$(readlink -f "$0" 2>/dev/null || realpath "$0" 2>/dev/null || echo "$0")"
  cat > "${HOME}/.shortcuts/Обновить Spotifast.sh" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
bash "${script_abs}" --force
echo ""
read -r -p "Нажми Enter для закрытия..." _
EOF
  chmod +x "${HOME}/.shortcuts/Обновить Spotifast.sh"

  echo ""
  echo "Готово! Подключение к ТВ проверено."
  echo "Конфиг сохранён: ${CONFIG_FILE}"
  echo "Ярлык Termux:Widget: ~/.shortcuts/Обновить Spotifast.sh"
  echo ""
  echo "Чтобы включить автоматическую проверку каждые 5 минут в фоне, выполни:"
  echo "  bash \"${script_abs}\" --install-cron"
}

do_install_cron() {
  local interval="${1:-5}"
  if ! [[ "${interval}" =~ ^[0-9]+$ ]] || [ "${interval}" -lt 1 ] || [ "${interval}" -gt 59 ]; then
    echo "Ошибка: интервал должен быть числом от 1 до 59 минут."
    exit 1
  fi
  mkdir -p "${CONFIG_DIR}"
  if ! command -v crontab >/dev/null 2>&1; then
    echo "Устанавливаю cronie..."
    pkg install -y cronie
  fi
  local script_abs
  script_abs="$(readlink -f "$0" 2>/dev/null || realpath "$0" 2>/dev/null || echo "$0")"
  local cron_line="*/${interval} * * * * PATH=/data/data/com.termux/files/usr/bin:/system/bin /data/data/com.termux/files/usr/bin/bash \"${script_abs}\" >> \"${LOG_FILE}\" 2>&1"
  (crontab -l 2>/dev/null | grep -Ev "termux-webos-update\.sh|spotifast-update" || true; echo "${cron_line}") | crontab -
  if ! pgrep -x crond >/dev/null 2>&1; then
    crond
  fi
  termux-wake-lock >/dev/null 2>&1 || true
  # Добавить автозапуск crond при старте Termux
  mkdir -p "${HOME}/.termux/boot"
  cat > "${HOME}/.termux/boot/start-spotifast-updater.sh" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
termux-wake-lock >/dev/null 2>&1 || true
crond
EOF
  chmod +x "${HOME}/.termux/boot/start-spotifast-updater.sh"
  echo "Автообновление включено (проверка каждые ${interval} мин., когда ТВ в сети)."
  echo "Лог: ${LOG_FILE}"
  echo "Важно: в настройках Android отключи оптимизацию батареи для Termux (Не ограничивать), чтобы система не усыпляла crond."
}

do_status() {
  echo "=== Статус автообновления Spotifast ==="
  if pgrep -x crond >/dev/null 2>&1; then
    echo "crond: ЗАПУЩЕН (PID: $(pgrep -x crond | tr '\n' ' '))"
  else
    echo "crond: ОСТАНОВЛЕН (запусти: crond)"
  fi
  echo ""
  echo "crontab:"
  crontab -l 2>/dev/null || echo "(пусто)"
  echo ""
  echo "Последняя установленная подпись:"
  if [ -f "${STATE_FILE}" ]; then
    cat "${STATE_FILE}"
  else
    echo "(ещё не устанавливалось)"
  fi
  echo ""
  echo "Последние 20 строк лога (${LOG_FILE}):"
  if [ -f "${LOG_FILE}" ]; then
    tail -n 20 "${LOG_FILE}"
  else
    echo "(лог отсутствует)"
  fi
}

renew_devmode_session() {
  local tv_ip="$1"
  local now last_renew=0
  now="$(date +%s)"
  if [ -f "${RENEW_TS_FILE}" ]; then
    last_renew="$(tr -d '[:space:]' < "${RENEW_TS_FILE}" 2>/dev/null || echo 0)"
  fi
  # Продлеваем таймер Developer Mode не чаще раза в 6 часов, чтобы не спамить сервер LG
  if [ $((now - last_renew)) -lt 21600 ]; then
    return 0
  fi
  local token
  token="$(ssh "${SSH_OPTS[@]}" "prisoner@${tv_ip}" "cat /var/luna/preferences/devmode_enabled 2>/dev/null || true" | tr -d '[:space:]')"
  if [ -n "${token}" ]; then
    if curl -fsS --max-time 8 \
      "https://developer.lge.com/secure/ResetDevModeSession.dev?sessionToken=${token}" \
      >/dev/null 2>&1; then
      printf '%s\n' "${now}" > "${RENEW_TS_FILE}"
      log "Таймер Developer Mode успешно продлён."
    fi
  fi
}

install_ipk_on_tv() {
  local tv_ip="$1"
  # Запускаем установку и ждём реального финального статуса (statusValue: 30 / installed или ошибку),
  # а не первого ответа subscribed:true. Таймаут 45 секунд.
  ssh "${SSH_OPTS[@]}" "prisoner@${tv_ip}" 'sh -c '\''
    OUT_FILE="/media/developer/temp/install.out"
    rm -f "$OUT_FILE"
    luna-send -i -a com.palm.ares.hermes luna://com.webos.appInstallService/dev/install \
      "{\"id\":\"com.ares.defaultName\",\"ipkUrl\":\"/media/developer/temp/spotifast.ipk\",\"subscribe\":true}" \
      > "$OUT_FILE" 2>&1 &
    LPID=$!
    i=0
    while [ "$i" -lt 45 ]; do
      if grep -qE "\"statusValue\":30|\"installed\"|\"FAILED\"|\"errorCode\"|\"returnValue\":false" "$OUT_FILE" 2>/dev/null; then
        break
      fi
      sleep 1
      i=$((i + 1))
    done
    kill "$LPID" 2>/dev/null || true
    wait "$LPID" 2>/dev/null || true
    cat "$OUT_FILE" 2>/dev/null || true
    rm -f "$OUT_FILE"
  '\'''
}

acquire_lock() {
  if mkdir "${LOCK_DIR}" 2>/dev/null; then
    printf '%s
' "$$" > "${LOCK_DIR}/pid"
    trap 'rm -rf "${LOCK_DIR}"' EXIT INT TERM
    return 0
  fi
  local old_pid=""
  if [ -f "${LOCK_DIR}/pid" ]; then
    old_pid="$(tr -d '[:space:]' < "${LOCK_DIR}/pid" 2>/dev/null || true)"
  fi
  if [ -n "${old_pid}" ] && kill -0 "${old_pid}" 2>/dev/null; then
    log "Обновление уже выполняется (PID ${old_pid}) — пропускаю параллельный запуск."
    return 1
  fi
  rm -rf "${LOCK_DIR}"
  if mkdir "${LOCK_DIR}" 2>/dev/null; then
    printf '%s
' "$$" > "${LOCK_DIR}/pid"
    trap 'rm -rf "${LOCK_DIR}"' EXIT INT TERM
    return 0
  fi
  return 1
}

do_update() {
  local force="${1:-0}"
  mkdir -p "${CONFIG_DIR}" "${TMP_DIR}"
  require_deps

  if ! acquire_lock; then
    exit 0
  fi

  if [ ! -f "${CONFIG_FILE}" ] || [ ! -f "${SSH_KEY}" ]; then
    echo "Сначала выполни настройку: bash $0 --setup"
    exit 1
  fi
  # shellcheck disable=SC1090
  source "${CONFIG_FILE}"

  if [ -z "${TV_IP:-}" ]; then
    echo "В ${CONFIG_FILE} не указан TV_IP. Запусти --setup."
    exit 1
  fi

  # Быстрая проверка, что ТВ в сети (если ТВ выключен — тихо выходим)
  if ! ssh "${SSH_OPTS[@]}" "prisoner@${TV_IP}" "true" >/dev/null 2>&1; then
    log "ТВ (${TV_IP}:9922) сейчас недоступен — пропускаю проверку."
    exit 0
  fi

  # Заодно продлеваем сессию Developer Mode (не чаще раза в 6 часов)
  renew_devmode_session "${TV_IP}"

  # Получаем последний webOS релиз (включая prerelease webos-v*)
  local rel_json
  rel_json="$(curl -fsSL --max-time 15 \
    -H "User-Agent: spotifast-termux-updater" \
    -H "Accept: application/vnd.github+json" \
    "https://api.github.com/repos/${REPO}/releases?per_page=10")"

  local ipk_info
  ipk_info="$(echo "${rel_json}" | jq -r '
    [ .[]
      | select(.draft == false)
      | . as $rel
      | (.assets // [])[]
      | select(.name | test("^rocks\\.spotifast\\.app_.*\\.ipk$"))
      | . as $asset
      | {
          tag: $rel.tag_name,
          name: $asset.name,
          url: $asset.browser_download_url,
          updated_at: $asset.updated_at,
          sha_url: (($rel.assets // []) | map(select(.name == ($asset.name + ".sha256"))) | .[0].browser_download_url // "")
        }
    ]
    | sort_by(.updated_at) | reverse | .[0] // empty
  ')"

  if [ -z "${ipk_info}" ]; then
    log "Не найден .ipk в релизах ${REPO}."
    exit 1
  fi

  local tag ipk_name ipk_url sha_url updated_at
  tag="$(echo "${ipk_info}" | jq -r '.tag')"
  ipk_name="$(echo "${ipk_info}" | jq -r '.name')"
  ipk_url="$(echo "${ipk_info}" | jq -r '.url')"
  sha_url="$(echo "${ipk_info}" | jq -r '.sha_url')"
  updated_at="$(echo "${ipk_info}" | jq -r '.updated_at')"

  # Быстрая проверка по SHA-256 (или updated_at), чтобы не качать .ipk повторно
  local remote_sig=""
  if [ -n "${sha_url}" ]; then
    remote_sig="$(curl -fsSL --max-time 10 -H "User-Agent: spotifast-termux-updater" "${sha_url}" | awk '{print $1}' | tr -d '[:space:]')"
  fi
  if [ -z "${remote_sig}" ]; then
    remote_sig="${tag}:${updated_at}"
  fi

  local last_sig=""
  if [ -f "${STATE_FILE}" ]; then
    last_sig="$(tr -d '[:space:]' < "${STATE_FILE}")"
  fi

  if [ "${force}" != "1" ] && [ -n "${last_sig}" ] && [ "${remote_sig}" = "${last_sig}" ]; then
    log "Уже установлена последняя сборка (${tag}, ${updated_at})."
    exit 0
  fi

  local local_ipk="${TMP_DIR}/${ipk_name}"
  local need_download=1
  if [ -f "${local_ipk}" ] && [ -n "${sha_url}" ] && [ "${#remote_sig}" -eq 64 ]; then
    local cached_sha
    cached_sha="$(sha256sum "${local_ipk}" | awk '{print $1}')"
    if [ "${cached_sha}" = "${remote_sig}" ]; then
      need_download=0
      log "Использую уже скачанный и проверенный ${ipk_name} (${tag})."
    fi
  fi

  if [ "${need_download}" -eq 1 ]; then
    local part_ipk="${local_ipk}.part.$$"
    rm -f "${part_ipk}"
    log "Скачиваю обновление ${ipk_name} (${tag})..."
    local curl_progress=(-sS)
    if [ -t 1 ]; then
      curl_progress=(-#)
    fi
    if ! curl -fL "${curl_progress[@]}" --retry 2 --retry-delay 2 --max-time 300       -H "User-Agent: spotifast-termux-updater" "${ipk_url}" -o "${part_ipk}"; then
      log "Не удалось скачать ${ipk_name}."
      rm -f "${part_ipk}"
      exit 1
    fi
    if [ -n "${sha_url}" ] && [ "${#remote_sig}" -eq 64 ]; then
      local actual_sha
      actual_sha="$(sha256sum "${part_ipk}" | awk '{print $1}')"
      if [ "${actual_sha}" != "${remote_sig}" ]; then
        log "Ошибка контрольной суммы SHA-256! Ожидалось ${remote_sig}, получено ${actual_sha}."
        rm -f "${part_ipk}"
        exit 1
      fi
    fi
    mv -f "${part_ipk}" "${local_ipk}"
  fi

  # Проверяем, открыт ли сейчас Spotifast на ТВ, и закрываем его перед установкой,
  # иначе webOS может не заменить бинарник или оставить старый процесс в памяти.
  local was_running
  was_running="$(ssh "${SSH_OPTS[@]}" "prisoner@${TV_IP}" \
    "luna-send -n 1 -a com.palm.ares.hermes luna://com.webos.applicationManager/running '{}' 2>/dev/null | grep -c '\"${APP_ID}\"' || ps 2>/dev/null | grep -v grep | grep -c '${APP_ID}' || true" \
    | head -n 1 | tr -d '[:space:]')"

  if [ "${was_running:-0}" -gt 0 ]; then
    log "Spotifast сейчас открыт на ТВ — закрываю перед установкой..."
    ssh "${SSH_OPTS[@]}" "prisoner@${TV_IP}" \
      "luna-send -n 1 -a com.palm.ares.hermes luna://com.webos.applicationManager/closeByAppId '{\"id\":\"${APP_ID}\"}'" \
      >/dev/null 2>&1 || true
    sleep 1
  fi

  log "Загружаю ${ipk_name} на ТВ (${TV_IP})..."
  # На LG webOS 3.5 отсутствует бинарник scp, поэтому передаём файл напрямую через SSH stdin
  ssh "${SSH_OPTS[@]}" "prisoner@${TV_IP}" "mkdir -p /media/developer/temp && cat > /media/developer/temp/spotifast.ipk" < "${local_ipk}"

  log "Устанавливаю на ТВ через appInstallService..."
  local install_out
  install_out="$(install_ipk_on_tv "${TV_IP}")"
  ssh "${SSH_OPTS[@]}" "prisoner@${TV_IP}" "rm -f /media/developer/temp/spotifast.ipk" >/dev/null 2>&1 || true
  rm -f "${local_ipk}"

  if echo "${install_out}" | grep -qE '"statusValue":30|"installed"'; then
    printf '%s\n' "${remote_sig}" > "${STATE_FILE}"
    log "Spotifast (${tag}) успешно обновлён на ТВ!"
    if [ "${was_running:-0}" -gt 0 ]; then
      log "Перезапускаю Spotifast на ТВ..."
      ssh "${SSH_OPTS[@]}" "prisoner@${TV_IP}" \
        "luna-send -n 1 -a com.palm.ares.hermes luna://com.webos.applicationManager/launch '{\"id\":\"${APP_ID}\"}'" \
        >/dev/null 2>&1 || true
    fi
    notify "Spotifast обновлён" "Версия ${tag} установлена на ТВ (${TV_IP})."
  else
    log "Ошибка установки на ТВ: ${install_out}"
    notify "Ошибка обновления Spotifast" "Не удалось установить ${tag} на ТВ."
    exit 1
  fi
}

case "${1:-}" in
  --setup)
    do_setup
    ;;
  --install-cron)
    do_install_cron "${2:-5}"
    ;;
  --status)
    do_status
    ;;
  --force)
    do_update 1
    ;;
  -h|--help)
    sed -n '2,11p' "$0"
    ;;
  *)
    do_update 0
    ;;
esac
