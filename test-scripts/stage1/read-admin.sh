# Source only in a fixture runner with xtrace disabled. Keep CLI output off disk
# and out of logs; never eval or source generated credentials as shell code.
read_admin() {
    local output line
    unset MCS_TEST_USERNAME MCS_TEST_PASSWORD
    output=$("$@" </dev/null) || return 1
    while IFS= read -r line; do
        case "$line" in
            'Username: '*) [[ -z ${MCS_TEST_USERNAME+x} ]] || return 1; MCS_TEST_USERNAME=${line#Username: } ;;
            'Password: '*) [[ -z ${MCS_TEST_PASSWORD+x} ]] || return 1; MCS_TEST_PASSWORD=${line#Password: } ;;
        esac
    done < <(printf '%s\n' "$output")
    [[ -n ${MCS_TEST_USERNAME:-} && -n ${MCS_TEST_PASSWORD:-} ]] || { echo 'Missing generated admin credentials' >&2; return 1; }
}
