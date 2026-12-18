Fact-check this report against the findings.

Report:
{{ $draft }}

Findings:
{% for f in $findings %}- {{ f.question }}: {{ f.answer }} (sources: {{ f.urls }})
{% endfor %}

List every claim the findings do not support, phrased as a question to research.
