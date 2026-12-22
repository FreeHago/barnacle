# Lets one user run the Barnacle helper without a password.
# Runs once with administrator rights: `on <program> <uid> <file>` or `off`.
# The file belongs to root, so it cannot be replaced without a password. Nothing runs in the background.
set -e
dir=/Library/PrivilegedHelperTools
rule=/etc/sudoers.d/barnacle

if [ "$1" = off ]; then
    rm -f "$rule" "$dir"/barnacle-helper-*
    exit
fi

[ -d "$dir" ] || install -d -o root -g wheel -m 755 "$dir"
rm -f "$rule" "$dir"/barnacle-helper-*
install -o root -g wheel -m 755 "$2" "$4"

# sudo ignores files with a dot in the name, so a bad rule cannot break anything.
umask 337
rm -f "$rule.new"
echo "#$3 ALL=(root) NOPASSWD: $4 --helper *" > "$rule.new"
visudo -cf "$rule.new" >/dev/null || { rm -f "$rule.new"; exit 1; }
mv -f "$rule.new" "$rule"
