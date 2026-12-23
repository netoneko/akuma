#!/bin/sh
# Turn a packed raw disk (scripts/ami/build-amd64.sh) into a completed EBS snapshot.
#
#   scripts/ami/upload-snapshot.sh RAW KEY SUBNET SG [NAME]
#
# RAW     the raw disk image; its size, rounded up to GiB, sizes the volume
# KEY     an ed25519 private key; its public half (KEY.pub, else ssh-keygen -y) goes to the
#         helper as user data
# SUBNET  a subnet with a route to an internet gateway (its AZ is the snapshot's)
# SG      a security group that admits TCP/22 from this machine
# NAME    tag for the helper, the volume and the snapshot (default akuma-ami-upload)
#
# A disposable Amazon Linux helper boots with an empty volume, the gzipped disk
# goes in over ssh stdin, the helper writes and re-reads it (SHA-256 must match),
# the volume is snapshotted, and the helper (and with it the volume) is
# terminated. The snapshot id is the last line of stdout.
#
# Environment:
#   AWS_REGION     default us-east-1 (the CLI's own default region is not used)
#   HELPER_TYPE    default t3.micro
#   HELPER_AMI     default the newest Amazon Linux 2023 x86_64 image
#   RAW_SHA256     the disk's SHA-256 if already known (e.g. from build-tokio-amis.sh's SHA256SUMS)
#   AMI_SSH        the ssh command; default OpenSSH with a throwaway known_hosts.
#                  On Akuma, whose /bin/ssh is the minimal client, use AMI_SSH="ssh -y".
#
# Order matters (docs/archive/AWS_ENA_EC2_ISSUES.md): the snapshot completes
# before the helper is terminated, and the helper is terminated on any exit.
set -eu

[ "$#" -ge 4 ] || { sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
raw=$1 key=$2 subnet=$3 sg=$4 name=${5:-akuma-ami-upload}
region=${AWS_REGION:-us-east-1}
helper_type=${HELPER_TYPE:-t3.micro}
aws="aws --region $region"
[ -s "$raw" ] || { echo "missing or empty: $raw" >&2; exit 1; }
[ -s "$key" ] || { echo "missing key: $key" >&2; exit 1; }

work=$(mktemp -d)
instance=
cleanup() {
    if [ -n "$instance" ]; then
        echo "terminating helper $instance" >&2
        $aws ec2 terminate-instances --instance-ids "$instance" >/dev/null || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

if [ -z "${AMI_SSH:-}" ]; then
    AMI_SSH="ssh -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$work/known_hosts -o ConnectTimeout=10 -o ServerAliveInterval=15"
fi

bytes=$(wc -c < "$raw" | tr -d ' ')
gib=$(( (bytes + 1073741823) / 1073741824 ))
want=${RAW_SHA256:-$(sha256sum "$raw" | cut -d ' ' -f1)}
if [ -s "$key.pub" ]; then
    pub=$(cat "$key.pub")
else
    pub=$(ssh-keygen -y -f "$key")
fi
echo "disk $raw: $bytes bytes, ${gib} GiB volume, sha256 $want" >&2

# describe-images, not the SSM public parameter: the lab's IAM user has no ssm:GetParameter.
ami=${HELPER_AMI:-$($aws ec2 describe-images --owners amazon \
    --filters 'Name=name,Values=al2023-ami-2023.*-kernel-*-x86_64' Name=state,Values=available \
    --query 'sort_by(Images,&CreationDate)[-1].ImageId' --output text)}
printf '#cloud-config\nssh_authorized_keys:\n  - %s\n' "$pub" > "$work/user-data"
instance=$($aws ec2 run-instances --image-id "$ami" --instance-type "$helper_type" \
    --subnet-id "$subnet" --security-group-ids "$sg" --associate-public-ip-address \
    --user-data "file://$work/user-data" \
    --block-device-mappings "DeviceName=/dev/sdf,Ebs={VolumeSize=$gib,VolumeType=gp3,DeleteOnTermination=true}" \
    --tag-specifications "ResourceType=instance,Tags=[{Key=Name,Value=$name}]" \
        "ResourceType=volume,Tags=[{Key=Name,Value=$name}]" \
    --query 'Instances[0].InstanceId' --output text)
echo "helper $instance ($helper_type, $ami)" >&2
$aws ec2 wait instance-running --instance-ids "$instance"
ip=$($aws ec2 describe-instances --instance-ids "$instance" \
    --query 'Reservations[0].Instances[0].PublicIpAddress' --output text)
vol=$($aws ec2 describe-instances --instance-ids "$instance" \
    --query 'Reservations[0].Instances[0].BlockDeviceMappings[?DeviceName==`/dev/sdf`].Ebs.VolumeId' --output text)
echo "helper ip $ip, target volume $vol" >&2

ssh_helper() { $AMI_SSH -i "$key" "ec2-user@$ip" "$@"; }
tries=0
until ssh_helper true 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 40 ] || { echo "helper never answered ssh" >&2; exit 1; }
    sleep 5
done

# Nitro names EBS NVMe devices by volume id; never guess nvme1n1.
dev=/dev/disk/by-id/nvme-Amazon_Elastic_Block_Store_$(echo "$vol" | tr -d -)
ssh_helper "test -b $dev"
gzip -1c "$raw" | ssh_helper "gunzip -c | sudo dd of=$dev bs=4M conv=fsync status=none"
# The last 64-hex word: Akuma's client prints "[ssh] connecting ..." on stdout first.
got=$(ssh_helper "sudo head -c $bytes $dev | sha256sum" | grep -oE '[0-9a-f]{64}' | tail -n 1)
[ "$got" = "$want" ] || { echo "sha256 mismatch on the volume: $got" >&2; exit 1; }
echo "volume sha256 matches" >&2

snap=$($aws ec2 create-snapshot --volume-id "$vol" --description "$name sha256 $want" \
    --tag-specifications "ResourceType=snapshot,Tags=[{Key=Name,Value=$name},{Key=sha256,Value=$want}]" \
    --query SnapshotId --output text)
echo "snapshot $snap: waiting for completion" >&2
$aws ec2 wait snapshot-completed --snapshot-ids "$snap"
echo "$snap"
