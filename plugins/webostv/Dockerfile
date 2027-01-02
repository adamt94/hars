FROM python:3.12-slim

WORKDIR /app
COPY requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt

COPY webostv_plugin.py ./

ENTRYPOINT ["python3", "-B", "-u", "/app/webostv_plugin.py"]
CMD ["--socket", "/config/plugins/run/webostv.sock"]
