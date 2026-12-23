#!/bin/sh
# Fails if an English build contains Ukrainian text: 4 or more Cyrillic letters in a row.
if LC_ALL=C grep -aqE "$(printf '([\320\321\322][\200-\277]){4}')" "$1"; then
    echo "Українські тексти в англійській збірці: $1"
    exit 1
fi
