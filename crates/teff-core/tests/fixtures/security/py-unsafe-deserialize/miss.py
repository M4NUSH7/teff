import json
import yaml

data = open("a").read()
obj = json.loads(data)
cfg = yaml.safe_load(open("c.yml"))
other = yaml.load(data, Loader=yaml.SafeLoader)
