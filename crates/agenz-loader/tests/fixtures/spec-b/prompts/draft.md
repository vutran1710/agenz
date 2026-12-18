Write a report on: {{ $run.input }}

Findings:
{% for f in $findings %}- {{ f.question }}: {{ f.answer }} (sources: {{ f.urls }})
{% endfor %}
{% if $style_check and not $style_check.ok %}Style fixes requested: {{ $style_check.notes }}{% endif %}
{% if $editor and $editor.revise %}Editor notes: {{ $editor.revise.notes }}{% endif %}

{% include "partials/report-format.md" %}
