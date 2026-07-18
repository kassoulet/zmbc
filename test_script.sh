source scripts/zmbc-encode.sh 2>/dev/null
mapfile -t G < <(group_inputs_by_prefix fake_009.mkv fake_010.mkv fake_002.mkv fake_001.mkv fake_999.mkv)
printf 'expected: fake_001 fake_002 fake_009 fake_010 fake_999\n'
printf 'actual:   '
for g in "${G[@]}"; do echo "$g"; done
echo
echo '=== test case 1: stuff_*.mkv ==='
mapfile -t G < <(group_inputs_by_prefix avi-repack/stuff_001.mkv avi-repack/stuff_002.mkv avi-repack/stuff_003.mkv)
printf 'got %d group(s):\n' "${#G[@]}"
for g in "${G[@]}"; do echo "  $g"; done
echo
echo '=== test case 2: astral_*.mkv with gap ==='
mapfile -t G < <(group_inputs_by_prefix avi-repack/astral_001.mkv avi-repack/astral_004.mkv avi-repack/astral_005.mkv avi-repack/astral_006.mkv)
printf 'got %d group(s):\n' "${#G[@]}"
for g in "${G[@]}"; do echo "  $g"; done
echo
echo '=== test case 3: full avi-repack/*.mkv ==='
mapfile -t G < <(group_inputs_by_prefix avi-repack/*.mkv)
printf 'got %d group(s):\n' "${#G[@]}"
for g in "${G[@]}"; do echo "  $g"; done
echo
echo '=== test case 4: singleton non-matching filename ==='
mapfile -t G < <(group_inputs_by_prefix random.mkv)
printf 'got %d group(s):\n' "${#G[@]}"
for g in "${G[@]}"; do echo "  $g"; done
echo
echo '=== test case 5: empty input ==='
mapfile -t G < <(group_inputs_by_prefix)
printf 'got %d group(s) (expected 0):\n' "${#G[@]}"
