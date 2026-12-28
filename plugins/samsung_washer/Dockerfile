FROM python:3.13-slim
WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY plugin.py washer.py transport.py LICENSE-LocalThings NOTICE ./
ENV WASHER_DATA=/data
ENTRYPOINT ["python", "-B", "-u", "plugin.py", "/run/hars/samsung_washer.sock"]
