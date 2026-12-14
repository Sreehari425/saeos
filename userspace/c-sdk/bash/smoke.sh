set -eu
case $BASH_VERSION in
    5.3.20\(*) ;;
    *) printf 'Unexpected Bash version: %s\n' "$BASH_VERSION" >&2; exit 1 ;;
esac

[[ "$(/bin/ldd "$BASH")" == *'/lib/libc.so.1'* ]]

file=$1/redirection
words=('two words' '*')
set -- "${words[@]}"
[[ $# == 2 && $1 == 'two words' && $2 == '*' ]]
[[ $(printf '%s\n' "${words[@]}" | /bin/cat) == $'two words\n*' ]]

printf '%s\n' '$literal' > "$file"
IFS= read -r line < "$file"
[[ $line == '$literal' ]]
rm "$file"

status=0
"$BASH" -c 'exit 37' || status=$?
[[ $status == 37 ]]

[[ $("$BASH" -c 'bind -P 2>/dev/null') == *'reverse-search-history'* ]]
printf '%s\n' 'Bash smoke: PASS'
