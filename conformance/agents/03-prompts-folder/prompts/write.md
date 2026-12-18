Write the post "{{ $outline.title }}".

Cover these points in order:
{% for p in $outline.points %}- {{ p }}
{% endfor %}

{% include "partials/audience.md" %}
