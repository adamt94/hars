FROM python:3.12-slim

WORKDIR /app
COPY requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt

COPY vesync_plugin.py ./

ENTRYPOINT ["python3", "-B", "-u", "/app/vesync_plugin.py"]
CMD ["--socket", "/config/plugins/run/vesync.sock"]
