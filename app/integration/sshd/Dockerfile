FROM alpine:3.22
RUN apk add --no-cache openssh-server openssh-keygen && adduser -D runner && echo "runner:$(head -c 36 /dev/urandom | base64)" | chpasswd
COPY sshd_config /etc/ssh/sshd_config
CMD ["sh","-ec","cp /user.pub /etc/ssh/authorized_keys; chmod 644 /etc/ssh/authorized_keys; ssh-keygen -A; exec /usr/sbin/sshd -D -e"]
