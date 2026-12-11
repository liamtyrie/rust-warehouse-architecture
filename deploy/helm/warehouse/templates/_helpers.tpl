{{- define "warehouse.labels" -}}
app.kubernetes.io/part-of: warehouse
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/instance: {{ .Release.Name }}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version }}
{{- end }}

{{- define "warehouse.image" -}}
{{ .Values.image.repository }}:{{ required "image.tag is required" .Values.image.tag }}
{{- end }}

{{/* Environment shared by every container: where Kafka and MongoDB are, and logging. */}}
{{- define "warehouse.env" -}}
- name: KAFKA_BROKERS
  value: {{ required "kafka.brokers is required" .Values.kafka.brokers | quote }}
- name: KAFKA_REPLICATION_FACTOR
  value: {{ .Values.kafka.replicationFactor | quote }}
- name: MONGODB_URI
  valueFrom:
    secretKeyRef:
      name: {{ required "mongodb.uriSecret.name is required" .Values.mongodb.uriSecret.name }}
      key: {{ .Values.mongodb.uriSecret.key }}
- name: LOG_FORMAT
  value: {{ .Values.logging.format | quote }}
- name: RUST_LOG
  value: {{ .Values.logging.level | quote }}
{{- if .Values.site.config }}
- name: WAREHOUSE_CONFIG
  value: /etc/warehouse/site/warehouse.toml
{{- end }}
{{- if .Values.catalog.productsCsv }}
- name: CATALOG_CSV
  value: /etc/warehouse/site/products.csv
{{- end }}
{{- end }}

{{- define "warehouse.siteConfigEnabled" -}}
{{- if or .Values.site.config .Values.catalog.productsCsv }}true{{ end }}
{{- end }}

{{- define "warehouse.volumeMounts" -}}
{{- if include "warehouse.siteConfigEnabled" . }}
- name: site
  mountPath: /etc/warehouse/site
  readOnly: true
{{- end }}
{{- end }}

{{- define "warehouse.volumes" -}}
{{- if include "warehouse.siteConfigEnabled" . }}
- name: site
  configMap:
    name: {{ .Release.Name }}-site
{{- end }}
{{- end }}

{{/* Pod spec for a one-off command (setup, import, the building simulation). Args: (dict "ctx" $ "command" list) */}}
{{- define "warehouse.jobPod" -}}
{{- $ := .ctx -}}
restartPolicy: {{ .restartPolicy | default "Never" }}
securityContext:
  {{- toYaml $.Values.podSecurityContext | nindent 2 }}
containers:
  - name: {{ .name }}
    image: {{ include "warehouse.image" $ }}
    imagePullPolicy: {{ $.Values.image.pullPolicy }}
    command: {{ toJson .command }}
    env:
      {{- include "warehouse.env" $ | nindent 6 }}
      {{- with .extraEnv }}
      {{- toYaml . | nindent 6 }}
      {{- end }}
    securityContext:
      {{- toYaml $.Values.securityContext | nindent 6 }}
    resources:
      {{- toYaml $.Values.resources | nindent 6 }}
    {{- with include "warehouse.volumeMounts" $ }}
    volumeMounts:
      {{- . | nindent 6 }}
    {{- end }}
{{- with include "warehouse.volumes" $ }}
volumes:
  {{- . | nindent 2 }}
{{- end }}
{{- end }}
