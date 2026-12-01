FROM scratch
COPY app.txt /srv/app.txt
ENV MODE=fixed
CMD ["/bin/true"]
