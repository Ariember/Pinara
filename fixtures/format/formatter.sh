case "$1" in
    no-read) printf 'partial output'; exit 0 ;;
    uppercase) tr '[:lower:]' '[:upper:]' ;;
    silent) cat >/dev/null ;;
    blank) cat >/dev/null; printf ' \r\n\t' ;;
    sleep) cat >/dev/null; sleep 10 ;;
    inherited-pipe) cat >/dev/null; printf 'partial output'; (sleep 10; printf 'late output') & ;;
    *) exit 1 ;;
esac
