#!/usr/bin/env bash
# A private OpenSSH session over pipes. No listener or installed SSH keys.
set -euo pipefail
umask 077
bin=$(realpath "${CARGO_TARGET_DIR:-target}/release")
mkdir -p scratch
d=$(mktemp -d "$PWD/scratch/ci-loop-XXXXXXXX")
trap 'rm -rf -- "$d"' EXIT
[[ $d =~ ^[a-zA-Z0-9/._-]+$ && $bin =~ ^[a-zA-Z0-9/._-]+$ ]] || {
    echo 'Use a checkout and target path without spaces or shell characters.' >&2
    exit 1
}
mkdir "$d/bin" "$d/store" "$d/origin" "$d/target"
for name in host client; do
    ssh-keygen -q -t ed25519 -N '' -f "$d/$name"
done
printf 'litze-test ' > "$d/known"
cat "$d/host.pub" >> "$d/known"
cat > "$d/sshd.conf" <<END
HostKey $d/host
AuthorizedKeysFile $d/client.pub
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers $(id -un)
DisableForwarding yes
PermitTTY no
SetEnv PATH=$bin:/usr/bin XDG_RUNTIME_DIR=/run/user/$(id -u)
END
cat > "$d/client.conf" <<END
Host litze-test
    HostName litze-test
    IdentityFile $d/client
    IdentitiesOnly yes
    IdentityAgent none
    BatchMode yes
    StrictHostKeyChecking yes
    UserKnownHostsFile $d/known
    GlobalKnownHostsFile /dev/null
    ProxyCommand /usr/bin/sshd -i -f $d/sshd.conf
END
printf '#!/bin/sh\nexec /usr/bin/ssh -F "%s/client.conf" "$@"\n' "$d" > "$d/bin/ssh"
chmod 700 "$d/bin/ssh"
export PATH="$d/bin:$bin:$PATH"
if [[ ${1:-} == cost ]]; then
    exec_cmd="$bin/examples/ci_cost"
    "$exec_cmd" ssh:litze-test
    exit
fi
cd "$d"
printf 'order_id\n' > routing
tree=$(litze-mount import store origin routing)
recipe='{"kind":"file","path":"routing","contains":["order_id"],"excludes":["request_id"]}'
if [[ -n ${LITZE_CI_IMAGE:-} ]]; then
    platform=$(podman image inspect --format '{{.Os}}/{{.Architecture}}' "$LITZE_CI_IMAGE")
    recipe=$(jq -n --arg image "$LITZE_CI_IMAGE" --arg platform "$platform" '{
        kind:"container",image:$image,platform:$platform,
        build:["/bin/sh","-c","tr a-z A-Z < routing"],
        test:["/bin/grep","-qx","ORDER_ID","/artifact"]
    }')
    printf 'ORDER_ID\n' > expected
else
    cp routing expected
fi
jq -n --arg base "$tree" --argjson recipe "$recipe" '{base:$base,recipe:$recipe}' > job
if [[ ${1:-} == policy ]]; then
    cat > choose.mr <<'EOF'
extern fn revision_count() -> Int
pub fn select() -> String uses [revision_count] {
    if revision_count() == 0 { "baseline" } else { "draft" }
}
EOF
    jq '{base,selector:{script:"choose.mr",grants:["revision_count"],fuel:10000,memory:1048576,checks:{baseline:.recipe}}}' job > selected
    mv selected job
    litze-ci plan store job > plan
    jq -e '.selection.selected == "baseline"' plan >/dev/null
    jq '.selection' plan > record
fi
litze-ci run store job local > here
litze-ci run store job ssh:litze-test > there
jq -e --slurpfile here here '.plan == $here[0].plan and .artifact == $here[0].artifact and .worker == "ssh:litze-test"' there >/dev/null
echo 'The local and SSH workers returned the same plan and artifact IDs.'
jq '{plan,worker,target:"target",previous:"empty"}' there > policy
litze-ci stage store job policy > staged
jq -e --slurpfile there there '.plan == $there[0].plan and .artifact == $there[0].artifact' staged >/dev/null
id=$(jq -er .id staged)
mv store offline
rm "$d/client"
if [[ ${1:-} == policy ]]; then
    rm choose.mr job
    jq -e --slurpfile here here '.plan == $here[0].plan' plan >/dev/null
    litze-ci replay record | jq -e --slurpfile record record '.replayed == $record[0].id' >/dev/null
    echo 'Morrow selected the baseline check. Replay matched after removing the script and store.'
fi
jq '.worker = "local"' policy > other
if litze-ci promote other "$id" 2> error; then exit 1; fi
litze-ci current target | jq -e '. == null' >/dev/null
litze-ci promote policy "$id" > live
litze-ci promote policy "$id" | cmp - live
litze-ci cat target | cmp - expected
echo 'Wrong worker rejected. Repeated promotion served the tested bytes offline.'
